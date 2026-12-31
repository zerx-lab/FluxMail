//! The mailbox's local results, search and synchronization controls.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
};

use super::search_editor::Run;

mod batch;
mod conversation;
mod coverage;
mod groups;
mod organizer;
mod pins;
mod recovery;
mod split;
mod swipes;

pub(super) use conversation::conversation;
pub(super) use groups::LAYOUTS as INBOX_LAYOUTS;
use recovery::{Behind, Report};
use split::ReaderSplit;
pub(super) use split::{reader_handle, reader_in_front, split_options, split_reader_surface};
pub(super) use swipes::action_label as swipe_label;

use fluxmail_proto::{
    AccountId, Correspondent, Event, FailureKind, GmailView, JunkState, MailCategory, MailView,
    Mailbox as Folder, MailboxId, MailboxRole, MessageId, MessageScope, MessageSummary,
    RemoteSearch, SavedSearchId, Screening, Search, SearchCriteria, SearchCursor, SearchScope,
};
use nsh_base::ColumnVisibility;
use nsh_core::{TouchEvent, TouchPhase, prelude::*};

use crate::{
    commands::{ListTarget, MailTargets, OrganizerSection, TriageAction, TriageTarget},
    extensions::{MailboxContext, SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{ComposeRequest, Mailbox, Nav, SettingsSection, Tab, ensure_nav},
    store::{
        ColumnLayout, InboxLayout, Load, Message, Preferences, Store, use_preferences, use_store,
    },
    ui::{self, Icon, PaneSurface, RING_WIDTH, Variant},
};

const PAGE_SIZE: u32 = 50;
const CACHED_SOURCES: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Unread,
    Starred,
}

impl Filter {
    fn matches(self, row: &MessageSummary) -> bool {
        match self {
            Self::All => true,
            Self::Unread => !row.flags.seen,
            Self::Starred => row.flags.flagged,
        }
    }
}

#[derive(Clone, PartialEq)]
enum Source {
    Mailbox(MessageScope),
    Archives(Rc<[ArchiveSource]>),
    Empty(AccountId),
    Search(Rc<Run>),
    /// The definition is part of the cache key. Editing a smart folder in
    /// place must not leave results for a previous account under its title.
    SmartFolder(SavedSearchId, Option<Rc<Run>>),
}

#[derive(Clone, Copy, PartialEq)]
enum ArchiveSource {
    Folder(MailboxId),
    Gmail(MailboxId),
}

impl ArchiveSource {
    fn id(self) -> MailboxId {
        match self {
            Self::Folder(id) | Self::Gmail(id) => id,
        }
    }

    fn scope(self) -> MessageScope {
        match self {
            Self::Folder(id) => MessageScope::Mailbox(id),
            Self::Gmail(all) => MessageScope::Gmail {
                all,
                view: GmailView::Archive,
            },
        }
    }
}

#[derive(PartialEq)]
struct Page {
    source: Source,
    /// How many rows were asked for. Changes since may have taken some away.
    limit: u32,
    rows: Vec<Rc<MessageSummary>>,
    more: bool,
    next: Option<SearchCursor>,
    remote: RemoteSearch,
}

/// What stands in for the rows of a list that shows none.
#[derive(Clone, Copy, PartialEq)]
enum Placeholder {
    Loading(&'static str),
    Failed,
    /// The pinned section holds all there is to show, folded away.
    PinnedFolded {
        count: usize,
        whole: bool,
    },
    /// Rows are loaded and the filter hides them all.
    Filtered {
        glyph: Icon,
        title: &'static str,
        more: bool,
    },
    NoResults,
    Unsynced {
        mailbox: Mailbox,
        title: &'static str,
        hint: &'static str,
    },
    Empty {
        mailbox: Mailbox,
        account: Option<AccountId>,
        needs_setup: bool,
    },
}

enum RowChange<'a> {
    Keep,
    Remove,
    Update(&'a MessageSummary),
}

/// What an event says about listed messages, for every place that shows
/// some.
enum Patch<'a> {
    AccountRemoved(AccountId),
    Folders(AccountId, &'a [Folder]),
    Removed(HashSet<MessageId>),
    Upserted(HashMap<MessageId, &'a MessageSummary>),
}

impl<'a> Patch<'a> {
    fn of(event: &'a Event) -> Option<Self> {
        Some(match event {
            Event::AccountRemoved { id } => Self::AccountRemoved(*id),
            Event::MailboxesChanged { account, mailboxes } => Self::Folders(*account, mailboxes),
            Event::MessagesRemoved { ids } => Self::Removed(ids.iter().copied().collect()),
            Event::MessagesUpserted(rows) => {
                Self::Upserted(rows.iter().map(|row| (row.id, row)).collect())
            }
            _ => return None,
        })
    }

    /// What becomes of `row`, which `source` lists.
    fn change(&self, store: Store, source: &Source, row: &MessageSummary) -> RowChange<'a> {
        let removed = match self {
            Self::AccountRemoved(id) => row.account == *id,
            Self::Folders(account, folders) => {
                row.account == *account
                    && !folders
                        .iter()
                        .any(|folder| folder.id == row.mailbox && source.includes_folder(folder))
            }
            Self::Removed(ids) => ids.contains(&row.id),
            Self::Upserted(rows) => {
                return match rows.get(&row.id) {
                    Some(&new) if new == row => RowChange::Keep,
                    Some(&new) if source.still_lists(store, row.mailbox, new) => {
                        RowChange::Update(new)
                    }
                    Some(_) => RowChange::Remove,
                    None => RowChange::Keep,
                };
            }
        };
        if removed {
            RowChange::Remove
        } else {
            RowChange::Keep
        }
    }
}

impl Page {
    /// Reflect changes to the visible prefix immediately. A fresh query fills
    /// any holes and finds new matches, including changes to the search index.
    fn apply(&self, store: Store, event: &Event) -> Option<Self> {
        let patch = Patch::of(event)?;
        self.patch_rows(|row| patch.change(store, &self.source, row))
    }

    fn patch_rows<'a>(
        &self,
        mut change: impl FnMut(&MessageSummary) -> RowChange<'a>,
    ) -> Option<Self> {
        let mut patched = None;
        let mut resort = false;
        for (index, row) in self.rows.iter().enumerate() {
            let change = change(row);
            if matches!(change, RowChange::Keep) && patched.is_none() {
                continue;
            }
            let rows = patched.get_or_insert_with(|| {
                let mut rows = Vec::with_capacity(self.rows.len());
                rows.extend(self.rows.iter().take(index).cloned());
                rows
            });
            match change {
                RowChange::Keep => rows.push(Rc::clone(row)),
                RowChange::Remove => {}
                RowChange::Update(new) => {
                    resort |= row.date != new.date;
                    rows.push(Rc::new(new.clone()));
                }
            }
        }
        let mut rows = patched?;
        if resort {
            rows.sort_unstable_by_key(|row| Reverse((row.date, row.id)));
        }
        Some(Self {
            source: self.source.clone(),
            limit: self.limit,
            rows,
            more: self.more,
            next: self.next.clone(),
            remote: self.remote.clone(),
        })
    }
}

/// What became of messages while a page was being read, the last word on
/// each: the answer can be older than that.
#[derive(Default)]
struct Missed {
    accounts: HashSet<AccountId>,
    gone: HashSet<MessageId>,
    rows: HashMap<MessageId, MessageSummary>,
}

impl Missed {
    fn note(&mut self, event: &Event) {
        match event {
            Event::AccountRemoved { id } => {
                self.accounts.insert(*id);
            }
            Event::MessagesRemoved { ids } => self.gone.extend(ids),
            Event::MessagesUpserted(rows) => self
                .rows
                .extend(rows.iter().map(|row| (row.id, row.clone()))),
            _ => {}
        }
    }

    /// `page` with that applied to it.
    fn amend(&self, store: Store, page: Page) -> Page {
        let upserted = Patch::Upserted(self.rows.iter().map(|(id, row)| (*id, row)).collect());
        let amended = page.patch_rows(|row| {
            if self.gone.contains(&row.id) || self.accounts.contains(&row.account) {
                RowChange::Remove
            } else {
                upserted.change(store, &page.source, row)
            }
        });
        amended.unwrap_or(page)
    }
}

impl Source {
    fn run(&self) -> Option<&Run> {
        match self {
            Self::Search(run) => Some(run),
            Self::SmartFolder(_, query) => query.as_deref(),
            _ => None,
        }
    }

    fn query(&self) -> Option<&Search> {
        self.run().map(|run| &run.query)
    }

    fn remote(&self) -> bool {
        self.query().is_some_and(|query| query.remote)
    }

    fn blocked(&self, store: Store, revoked: Signal<Option<Source>>) -> Option<&'static str> {
        if revoked.with(|held| held.as_ref() == Some(self)) {
            return Some("search.server.changed");
        }
        self.run().and_then(|run| run.blocked(store))
    }

    fn includes_folder(&self, folder: &Folder) -> bool {
        match self {
            Self::Mailbox(MessageScope::Mailbox(id)) => folder.id == *id,
            Self::Mailbox(MessageScope::Role(role)) => folder.role == *role,
            Self::Mailbox(MessageScope::Gmail { all, .. }) => folder.id == *all,
            Self::Mailbox(MessageScope::View(MailView::Category(_) | MailView::Screened)) => {
                folder.role == MailboxRole::Inbox
            }
            Self::Mailbox(MessageScope::View(_)) => folder.selectable,
            Self::Archives(sources) => sources.iter().any(|source| source.id() == folder.id),
            Self::Empty(_) => false,
            Self::Search(..) | Self::SmartFolder(..) => {
                self.query().is_some_and(|query| match query.scope {
                    SearchScope::Account(id) => folder.account == id,
                    SearchScope::Mailbox(id) => folder.id == id,
                    SearchScope::Role(role) => folder.role == role,
                    SearchScope::All => true,
                })
            }
        }
    }

    /// Whether it lists whole folders, so any message of them belongs in it.
    fn lists_folders(&self) -> bool {
        matches!(
            self,
            Self::Mailbox(MessageScope::Mailbox(_) | MessageScope::Role(_)) | Self::Archives(_)
        )
    }

    /// Whether a message filed in another folder leaves it.
    fn drops_filed(&self) -> bool {
        self.lists_folders()
            || matches!(
                self,
                Self::Mailbox(MessageScope::View(MailView::Category(_)))
            )
    }

    /// The scopes to ask for all it lists; none for a search.
    fn scopes(&self) -> Vec<MessageScope> {
        match self {
            Self::Mailbox(scope) => vec![*scope],
            Self::Archives(sources) => sources.iter().map(|source| source.scope()).collect(),
            Self::Empty(_) | Self::Search(..) | Self::SmartFolder(..) => Vec::new(),
        }
    }

    /// Whether `new`, listed here until now from the folder `was`, still is.
    fn still_lists(&self, store: Store, was: MailboxId, new: &MessageSummary) -> bool {
        let keeps_snoozed = matches!(
            self,
            Self::Search(..)
                | Self::SmartFolder(..)
                | Self::Mailbox(MessageScope::View(MailView::Snoozed))
        );
        (keeps_snoozed || new.snoozed_until.is_none())
            && self.keeps(store, new)
            && (new.mailbox == was
                || store
                    .managed_folder(new.mailbox)
                    .is_some_and(|folder| self.includes_folder(&folder)))
    }

    /// Whether it still holds the message read from it though its page, with
    /// `more` rows to load, no longer lists it: the message only fell off
    /// the loaded rows or stopped matching, as an unread one does when read.
    fn still_holds(&self, store: Store, read: &Reading, more: bool) -> bool {
        // A Gmail view follows the labels, which the summary does not tell.
        let by_labels = match self {
            Self::Mailbox(MessageScope::Gmail { .. }) => true,
            Self::Archives(sources) => sources.contains(&ArchiveSource::Gmail(read.home)),
            _ => false,
        };
        (more || !by_labels)
            && read.row.mailbox == read.home
            && self.still_lists(store, read.home, &read.row)
            && store
                .managed_folder(read.home)
                .is_some_and(|folder| self.includes_folder(&folder))
    }

    /// Whether pinned messages get a section over its other rows.
    fn has_pinned_section(&self) -> bool {
        self.lists_folders()
            || matches!(
                self,
                Self::Mailbox(
                    MessageScope::Gmail { .. }
                        | MessageScope::View(
                            MailView::Everything
                                | MailView::Starred
                                | MailView::Important
                                | MailView::Category(_)
                                | MailView::Tag(_)
                        )
                )
            )
    }

    /// Whether `row` still belongs here as far as it being pinned, set aside
    /// or its sender go, by the engine's rules: All Mail, junk and trash
    /// list what is set aside, and only an inbox keeps screened mail out.
    fn keeps(&self, store: Store, row: &MessageSummary) -> bool {
        let clear = row.screening == Screening::Clear;
        match self {
            Self::Search(..) | Self::SmartFolder(..) | Self::Empty(_) => true,
            Self::Mailbox(MessageScope::View(view)) => match view {
                MailView::Everything | MailView::Snoozed => true,
                MailView::SetAside => row.set_aside,
                MailView::Pinned => row.pinned && !row.set_aside && clear,
                MailView::Screened => row.screening == Screening::Held && !row.set_aside,
                _ => !row.set_aside && clear,
            },
            Self::Mailbox(_) | Self::Archives(_) => {
                if !row.set_aside && clear {
                    return true;
                }
                let role = store.managed_folder(row.mailbox).map(|folder| folder.role);
                (!row.set_aside
                    || matches!(
                        role,
                        Some(MailboxRole::All | MailboxRole::Junk | MailboxRole::Trash)
                    ))
                    && (clear || role != Some(MailboxRole::Inbox))
            }
        }
    }
}

#[derive(Clone, PartialEq)]
struct Snapshot {
    revision: u64,
    page: Rc<Page>,
}

/// The message last read from the list as it is now, and the folder it was
/// read in.
#[derive(Clone)]
struct Reading {
    home: MailboxId,
    row: Rc<MessageSummary>,
}

/// The message being read and the rows around it, to know its neighbours
/// once it is gone.
struct Trail {
    source: Source,
    rows: Rc<[MessageId]>,
    open: MessageId,
    /// The listed message the open one was reached from, when it is not
    /// listed itself.
    from: Option<MessageId>,
}

impl Trail {
    /// The row to go on with once the open one left: the one it was reached
    /// from, else the next that `stays`, else the one before.
    fn neighbour(&self, stays: impl Fn(MessageId) -> bool) -> Option<MessageId> {
        if let Some(from) = self.from.filter(|from| stays(*from)) {
            return Some(from);
        }
        let place = self.from.unwrap_or(self.open);
        let at = self.rows.iter().position(|id| *id == place)?;
        let (earlier, rest) = self.rows.split_at(at);
        let stays = |id: &&MessageId| stays(**id);
        rest.iter()
            .skip(1)
            .find(stays)
            .or_else(|| earlier.iter().rev().find(stays))
            .copied()
    }
}

#[derive(Clone, Copy)]
pub(super) struct MailList {
    layout: Option<ColumnLayout>,
    account: Memo<Option<AccountId>>,
    folder: Memo<Option<Folder>>,
    draft: Signal<String>,
    source: Memo<Source>,
    sync: Memo<Report>,
    coverage: super::search_editor::Coverage,
    search: Signal<Option<Rc<Run>>>,
    revoked: Signal<Option<Source>>,
    blocked: Memo<Option<&'static str>>,
    filter: Signal<Filter>,
    /// The split-inbox category the unified inbox shows while it is laid out
    /// by category; `None` shows the whole inbox.
    inbox_category: Signal<Option<MailCategory>>,
    limit: Signal<u32>,
    selection: Signal<Option<MessageId>>,
    auto_selected: Signal<bool>,
    detached: Signal<Option<Rc<MessageSummary>>>,
    reading: Stored<Option<Reading>>,
    scroll_target: Signal<Option<MessageId>>,
    page: Resource<(), Message>,
    displayed: Memo<Option<Rc<Page>>>,
    /// The messages of the pinned section, folded away or not.
    pinned: Memo<Vec<Rc<MessageSummary>>>,
    visible: Memo<Vec<Rc<MessageSummary>>>,
    /// Whether it lists an inbox.
    inbox: Memo<bool>,
    /// What the inbox lists while it is laid out in groups, and how.
    grouped: Memo<Option<(MessageScope, InboxLayout)>>,
    /// The messages the groups show, in their order.
    grouped_rows: Signal<Vec<Rc<MessageSummary>>>,
    batch: batch::Selection,
    /// The message the first click of a double click hit.
    first_click: Stored<Option<MessageId>>,
}

/// What a press on a message row is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowPress {
    /// A first click, or a key.
    Single,
    /// The second click of a double click on one message.
    Double,
    /// A second click that found another message under the pointer, the
    /// rows having moved after the first: it does nothing.
    Stray,
}

/// Shared reactive coordination handle for the 3-column mail workspace
/// (`MailSidebarModule`, `MailListModule`, `MailReaderModule`).
///
/// Provided automatically by `mail_surface`, or lazily created on demand when
/// any mail sub-module is mounted standalone in a custom layout.
#[derive(Clone, Copy)]
pub(crate) struct MailWorkspace {
    pub(crate) list: MailList,
    pub(crate) selected: Memo<Option<Rc<MessageSummary>>>,
    pub(crate) auto_selected: Signal<bool>,
    pub(crate) outbox: Signal<bool>,
    /// The message kept beside the selected one on the desktops.
    pub(crate) split: ReaderSplit,
}

/// Creates and provides a fresh [`MailWorkspace`] in the current component scope.
pub(super) fn provide_mail_workspace(layout: Option<ColumnLayout>) -> MailWorkspace {
    let store = use_store();
    let nav = ensure_nav();
    let list = MailList::new(store, nav, layout);
    super::mail::follow_mail_target(store, nav);
    let selected = list.selected();
    let outbox = signal(false);
    let ws = MailWorkspace {
        list,
        selected,
        auto_selected: list.auto_selected,
        outbox,
        split: ReaderSplit::new(),
    };
    provide_context(ws);
    ws
}

/// Returns the ambient [`MailWorkspace`], creating and providing one if a
/// sub-module was mounted standalone outside `mail_surface`.
pub(crate) fn ensure_mail_workspace() -> MailWorkspace {
    if let Some(ws) = use_context::<MailWorkspace>() {
        ws
    } else {
        provide_mail_workspace(None)
    }
}

/// Standalone hot-swappable mail list column surface.
pub(crate) fn mail_list_surface() -> AnyElement {
    let store = use_store();
    let nav = ensure_nav();
    let ws = ensure_mail_workspace();
    ensure_extensions()
        .render_surface(SurfaceId::MAIL_LIST, move || {
            mailbox(store, nav, ws.list, ws.outbox)
        })
        .into_element()
}

impl MailList {
    fn new(store: Store, nav: Nav, layout: Option<ColumnLayout>) -> Self {
        let account = computed(move || nav.mail_account(store));
        let folder_id = computed(move || nav.folder(store));
        let folder = computed(move || store.managed_folder(folder_id.get()?));
        let search = signal(None::<Rc<Run>>);
        let revoked = signal(None::<Source>);
        // A temporary query has its own approval. Submitting or clearing
        // it cannot restore a revoked smart-folder search underneath.
        let folder_revoked = signal(None::<Source>);
        let revocation = move |source: &Source| {
            if matches!(source, Source::SmartFolder(..)) {
                folder_revoked
            } else {
                revoked
            }
        };
        let draft = signal(String::new());
        let filter = signal(Filter::All);
        let inbox_category = signal(None::<MailCategory>);
        let prefs = use_preferences();
        let mailbox_scope = computed(move || {
            if let Some(id) = folder_id.get() {
                return nav.gmail_view().map_or(MessageScope::Mailbox(id), |view| {
                    MessageScope::Gmail { all: id, view }
                });
            }
            let scope = nav
                .unified_mailbox()
                .and_then(Mailbox::scope)
                .unwrap_or(MessageScope::Role(MailboxRole::Inbox));
            if prefs.inbox_layout() == InboxLayout::Categories
                && scope == MessageScope::Role(MailboxRole::Inbox)
                && let Some(category) = inbox_category.get()
            {
                return MessageScope::View(MailView::Category(category));
            }
            scope
        });
        let smart = computed(move || {
            let Some(Mailbox::SmartFolder(id)) = nav.unified_mailbox() else {
                return None;
            };
            store.saved_search(id)
        });
        let saved = Run::saved(store, smart);
        let source = computed(move || {
            let folder = saved.get();
            if let Some(term) = search.get() {
                return Source::Search(term);
            }
            // An account without folders must never fall through to the unified inbox.
            if let Some(id) = account.get()
                && folder_id.get().is_none()
            {
                return Source::Empty(id);
            }
            if let Some(Mailbox::SmartFolder(id)) = nav.unified_mailbox() {
                return Source::SmartFolder(id, folder);
            }
            let scope = mailbox_scope.get();
            if scope == MessageScope::Role(MailboxRole::Archive) {
                let folders = store.mailboxes();
                let gmail = |f: &Folder| {
                    f.role == MailboxRole::All
                        && f.selectable
                        && store
                            .folder_support(f.account)
                            .is_some_and(|support| support.labels)
                };
                if folders.iter().any(|f| {
                    gmail(f) || (f.role != MailboxRole::Archive && prefs.is_archive_folder(f))
                }) {
                    let sources = folders
                        .iter()
                        .filter_map(|f| {
                            if gmail(f) {
                                Some(ArchiveSource::Gmail(f.id))
                            } else {
                                prefs
                                    .is_archive_folder(f)
                                    .then_some(ArchiveSource::Folder(f.id))
                            }
                        })
                        .collect();
                    return Source::Archives(sources);
                }
            }
            Source::Mailbox(scope)
        });
        let limit = signal(PAGE_SIZE);
        let selection = signal(None);
        let auto_selected = signal(false);
        let detached = signal(None::<Rc<MessageSummary>>);
        let scroll_target = signal(None);
        let selection_batch = batch::Selection::new();
        // Switching folders must not retain selection, search or page depth.
        effect(move || {
            let _scope = (account.get(), mailbox_scope.get(), nav.unified_mailbox());
            batch(|| {
                draft.set(String::new());
                search.set(None);
                revoked.set(None);
                folder_revoked.set(None);
                filter.set(Filter::All);
                selection_batch.clear();
                selection.set(None);
                auto_selected.set(false);
                detached.set(None);
                scroll_target.set(None);
                limit.set(PAGE_SIZE);
            });
        });
        let cached = signal(VecDeque::<Snapshot>::new());
        let active_page = signal(None::<Snapshot>);
        effect(move || {
            if !matches!(store.load(), Load::Ready) {
                active_page.set(None);
                cached.set(VecDeque::new());
            } else if source.with(|source| {
                active_page.with_untracked(|page| {
                    page.as_ref()
                        .is_some_and(|page| &page.page.source != source)
                })
            }) {
                active_page.set(None);
            }
        });
        let grouped_rows = signal(Vec::<Rc<MessageSummary>>::new());
        // The message being read that just left the list, and what the last
        // event took from it: neither is a neighbour to go on with.
        let gone = stored(None::<MessageId>);
        let taken = stored(HashSet::<MessageId>::new());
        let reading = stored(None::<Reading>);
        // Kept while a page is being read.
        let missed = stored(None::<Missed>);
        // Hears each event before the list does: a pinned row that left must
        // not still be there when the list looks for the open message.
        let pins = pins::Pins::follow(store, source);
        let subscription = store.subscribe_events(move |event| {
            selection_batch.archiving.follow(event);
            let left: Option<HashSet<MessageId>> = match event {
                Event::MessagesUpserted(rows) => Some(source.with_untracked(|source| {
                    rows.iter()
                        .filter(|row| {
                            !source.still_lists(store, row.mailbox, row)
                                || store
                                    .managed_folder(row.mailbox)
                                    .is_none_or(|folder| !source.includes_folder(&folder))
                        })
                        .map(|row| row.id)
                        .collect()
                })),
                Event::MessagesRemoved { ids } => Some(ids.iter().copied().collect()),
                _ => None,
            };
            if let Some(left) = left {
                taken.replace(left);
            }
            reading.with(|reading| {
                let Some(read) = reading else { return };
                let id = read.row.id;
                let removed = match event {
                    Event::MessagesUpserted(rows) => {
                        if let Some(row) = rows.iter().find(|row| row.id == id) {
                            read.row = Rc::new(row.clone());
                        }
                        false
                    }
                    Event::MessagesRemoved { ids } => ids.contains(&id),
                    Event::AccountRemoved { id } => *id == read.row.account,
                    Event::MailboxesChanged { account, mailboxes } => {
                        *account == read.row.account
                            && !mailboxes.iter().any(|folder| folder.id == read.row.mailbox)
                    }
                    _ => false,
                };
                if removed {
                    *reading = None;
                }
            });
            // History can point outside this folder or its loaded prefix. Keep
            // the reader current without changing the mailbox or its cursor.
            if let Some(open) = detached.get_untracked() {
                let id = open.id;
                let close = move || {
                    gone.replace(Some(id));
                    detached.set(None);
                };
                match event {
                    Event::MessagesUpserted(rows) => {
                        if let Some(row) = rows.iter().find(|row| row.id == open.id) {
                            // One opened from the list or its groups goes as
                            // its row does.
                            let listed = reading.with(|read| {
                                read.as_ref().is_some_and(|read| read.row.id == open.id)
                            }) || grouped_rows
                                .with_untracked(|rows| rows.iter().any(|row| row.id == open.id));
                            if row.mailbox == open.mailbox
                                && !(listed && taken.with(|taken| taken.contains(&open.id)))
                            {
                                detached.set(Some(Rc::new(row.clone())));
                            } else {
                                close();
                            }
                        }
                    }
                    Event::MessagesRemoved { ids } if ids.contains(&open.id) => close(),
                    Event::AccountRemoved { id } if *id == open.account => close(),
                    Event::MailboxesChanged { account, mailboxes }
                        if *account == open.account
                            && !mailboxes.iter().any(|folder| folder.id == open.mailbox) =>
                    {
                        close();
                    }
                    _ => {}
                }
            }
            missed.with(|missed| {
                if let Some(missed) = missed {
                    missed.note(event);
                }
            });
            let next = active_page.with_untracked(|active| {
                let active = active.as_ref()?;
                let page = active.page.apply(store, event)?;
                Some(Snapshot {
                    page: Rc::new(page),
                    revision: active.revision,
                })
            });
            if next.is_some() {
                active_page.set(next);
            }
        });
        cleanup(move || store.unsubscribe_event(subscription));
        let failed = stored(None::<(Source, Message)>);
        // The revision the latest load reads, and what asks for another load.
        let started = stored(None::<u64>);
        let again = signal(0_u64);
        let local_refresh = stored(None::<Source>);
        let page = resource(
            move || {
                matches!(store.load(), Load::Ready).then(|| {
                    again.with(|_| ());
                    let revision = untracked(|| store.mail_revision());
                    (source.get(), revision, limit.get())
                })
            },
            move |(source, revision, limit), info| async move {
                let local = local_refresh.replace(None).as_ref() == Some(&source);
                // Source switches always requery the first page. Pagination may
                // take a matching, current prefix without loading it again.
                let previous = active_page.with_untracked(|cached| {
                    cached
                        .as_ref()
                        .filter(|entry| {
                            !local
                                && !info.refetching
                                && (entry.revision == revision || source.remote())
                                && entry.page.source == source
                                && entry.page.more
                                && u32::try_from(entry.page.rows.len())
                                    .is_ok_and(|count| count < limit)
                        })
                        .map(|entry| Rc::clone(&entry.page))
                });
                started.replace(Some(revision));
                missed.replace(Some(Missed::default()));
                let loaded = load(
                    store,
                    source.clone(),
                    limit,
                    previous.as_deref(),
                    local,
                    revocation(&source),
                )
                .await;
                let since = missed.replace(None).unwrap_or_default();
                let page = match loaded {
                    Ok(page) => {
                        failed.replace(None);
                        Rc::new(since.amend(store, page))
                    }
                    Err(error) => {
                        let repeated = failed.with(|known| {
                            known.as_ref().is_some_and(|(previous, message)| {
                                previous == &source && message == &error
                            })
                        });
                        if info.refetching || !repeated {
                            store.report("mail.list_failed", error.clone());
                            failed.replace(Some((source, error.clone())));
                        }
                        return Err(error);
                    }
                };
                let snapshot = Snapshot { revision, page };
                active_page.set(Some(snapshot.clone()));
                let page = Rc::clone(&snapshot.page);
                cached.update(|known| {
                    known.retain(|entry| {
                        entry.revision == revision && entry.page.source != page.source
                    });
                    const PREFIX: usize = PAGE_SIZE as usize;
                    let prefix =
                        if !matches!(page.source, Source::Search(..) | Source::SmartFolder(..))
                            && page.rows.len() > PREFIX
                        {
                            Rc::new(Page {
                                source: page.source.clone(),
                                limit: PAGE_SIZE,
                                rows: page.rows.iter().take(PREFIX).cloned().collect(),
                                more: true,
                                next: None,
                                remote: RemoteSearch::NotRequested,
                            })
                        } else {
                            page
                        };
                    known.push_front(Snapshot {
                        revision,
                        page: prefix,
                    });
                    known.truncate(CACHED_SOURCES);
                });
                Ok(())
            },
        );
        // A resource drops its running load for a new one, so mail that keeps
        // changing would never let a long list finish. What changes during a
        // load is read by one more after it.
        effect(move || {
            // Server hits publish their own upserts. Keep this snapshot
            // (events still patch changed and removed rows) until another
            // explicit submission, retry or page request.
            if source.with(Source::remote) {
                return;
            }
            let newest = store.mail_revision();
            if !page.loading() && started.get().is_some_and(|read| read != newest) {
                again.update(|turn| *turn = turn.wrapping_add(1));
            }
        });
        let displayed = computed(move || {
            if !matches!(store.load(), Load::Ready) {
                return None;
            }
            let revision = store.mail_revision();
            source.with(|source| {
                active_page
                    .with(|value| {
                        value
                            .as_ref()
                            .filter(|value| &value.page.source == source)
                            .map(|value| Rc::clone(&value.page))
                    })
                    .or_else(|| {
                        cached.with(|known| {
                            known
                                .iter()
                                .find(|entry| {
                                    entry.revision == revision && &entry.page.source == source
                                })
                                .map(|entry| Rc::clone(&entry.page))
                        })
                    })
            })
        });
        let blocked =
            computed(move || source.with(|source| source.blocked(store, revocation(source))));
        // A changed or unavailable server invalidates the displayed snapshot.
        // Keep the replacement local even if the worker recovers before the
        // resource actually runs. Recovery alone must not send another query.
        effect(move || {
            if blocked.get().is_some()
                && !page.loading()
                && page.with_error(|error| error.is_none())
                && displayed.with(|page| {
                    page.as_ref()
                        .is_some_and(|page| page.remote != RemoteSearch::NotRequested)
                })
            {
                local_refresh.replace(Some(source.get_untracked()));
                page.refetch();
            }
        });
        // Look up an exact jump directly by ID. Old messages can be many
        // pages away, and extending the normal page would load unrelated mail.
        let jump_key = computed(move || {
            if !matches!(store.load(), Load::Ready) {
                return None;
            }
            let id = nav.pending_message()?;
            Some((id, mailbox_scope.get(), store.mail_revision()))
        });
        let jump = resource(
            move || jump_key.get(),
            move |(id, scope, _revision), _| async move {
                if let Some(row) = displayed.with(|page| {
                    page.as_ref()
                        .filter(|page| page.source == Source::Mailbox(scope))?
                        .rows
                        .iter()
                        .find(|row| row.id == id)
                        .cloned()
                }) {
                    return Ok(row);
                }
                let row = store
                    .message_summary(id)
                    .await
                    .map_err(|error| match error {
                        Message::NotFound => Message::MailOperation,
                        other => other,
                    })?;
                if let MessageScope::Mailbox(folder) = scope
                    && row.mailbox != folder
                {
                    return Err(Message::MailOperation);
                }
                Ok(Rc::new(row))
            },
        );
        let pinned = computed(move || {
            let current_filter = filter.get();
            let selected_id = selection.get();
            let mut rows =
                displayed.with(|page| source.with(|source| pins.of(source, page.as_deref())));
            rows.retain(|row| selected_id == Some(row.id) || current_filter.matches(row));
            rows
        });
        let inbox = computed(move || {
            source.with(|source| match source {
                Source::Mailbox(
                    MessageScope::Role(MailboxRole::Inbox)
                    | MessageScope::View(MailView::Category(_)),
                ) => true,
                Source::Mailbox(MessageScope::Mailbox(_)) => folder.with(|folder| {
                    folder
                        .as_ref()
                        .is_some_and(|folder| folder.role == MailboxRole::Inbox)
                }),
                _ => false,
            })
        });
        let grouped = computed(move || {
            let layout = prefs.inbox_layout();
            let Source::Mailbox(scope) = source.get() else {
                return None;
            };
            // The categories are every account's together, so one account's
            // inbox stays a list, and a category itself needs no groups.
            // Categories are chips over one list, not groups of their own.
            let fits = match layout {
                InboxLayout::Senders | InboxLayout::Domains => inbox.get(),
                InboxLayout::List | InboxLayout::Categories => false,
            };
            (fits && filter.get() == Filter::All).then_some((scope, layout))
        });
        // Rows picked in the list must not take commands while another
        // layout hides them, wherever the layout was changed.
        effect(move || {
            grouped.with(|_| ());
            selection_batch.clear();
        });
        let visible = computed(move || {
            let current_filter = filter.get();
            let selected_id = selection.get();
            let folded = prefs.pinned_folded();
            displayed.with(|page| {
                let rows = page.as_ref().map_or(&[][..], |page| page.rows.as_slice());
                // In list-only mode a notification's exact destination must
                // still be reachable after closing its standalone reader tab.
                // It stays first while detached: a page loading beneath it
                // must not carry it out of view.
                let destination = layout
                    .is_some_and(ColumnLayout::mail_list_only)
                    .then(|| detached.get())
                    .flatten();
                let target = destination.as_ref().map(|target| target.id);
                pinned.with(|pinned| {
                    let section: HashSet<_> = pinned.iter().map(|row| row.id).collect();
                    destination
                        .into_iter()
                        .chain(
                            pinned
                                .iter()
                                .filter(|row| !folded && target != Some(row.id))
                                .cloned(),
                        )
                        .chain(
                            rows.iter()
                                .filter(|row| {
                                    target != Some(row.id)
                                        && !section.contains(&row.id)
                                        && (selected_id == Some(row.id)
                                            || current_filter.matches(row))
                                })
                                .cloned(),
                        )
                        .collect()
                })
            })
        });
        let list = Self {
            layout,
            account,
            folder,
            draft,
            source,
            sync: computed(move || {
                source.with(|source| Report::read(store, source, account.get()))
            }),
            coverage: super::search_editor::Coverage::new(store, move || {
                displayed.with(|page| {
                    let page = page.as_ref()?;
                    if page.remote == RemoteSearch::Complete {
                        return None;
                    }
                    Some(page.source.query()?.scope)
                })
            }),
            search,
            revoked,
            blocked,
            filter,
            inbox_category,
            limit,
            selection,
            auto_selected,
            detached,
            reading,
            scroll_target,
            page,
            displayed,
            pinned,
            visible,
            inbox,
            grouped,
            grouped_rows,
            batch: selection_batch,
            first_click: stored(None),
        };
        // A row removed from the current page (moved, deleted, or gone with
        // its account) must not leave the reader pointing at a stale id. One
        // that only fell off the loaded rows, or stopped matching a smart
        // folder, stays open by itself.
        effect(move || {
            let aside = detached.with(|open| open.as_ref().map(|open| open.id));
            let Some(selected) = selection.get() else {
                reading.with(|read| {
                    if read.as_ref().map(|read| read.row.id) != aside {
                        *read = None;
                    }
                });
                return;
            };
            let find =
                |rows: &[Rc<MessageSummary>]| rows.iter().find(|row| row.id == selected).cloned();
            let Some((listed, more)) = displayed.with(|page| {
                page.as_ref()
                    .map(|page| (find(page.rows.as_slice()), page.more))
            }) else {
                return;
            };
            let read = reading.get().filter(|read| read.row.id == selected);
            if let Some(row) = listed.or_else(|| pinned.with(|rows| find(rows.as_slice()))) {
                let home = read.map_or(row.mailbox, |read| read.home);
                reading.replace(Some(Reading { home, row }));
                return;
            }
            let held = read.filter(|read| {
                !list.mail_list_only()
                    && source.with(|source| source.still_holds(store, read, more))
            });
            match held {
                Some(read) => batch(|| {
                    selection.set(None);
                    detached.set(Some(read.row));
                }),
                None => {
                    gone.replace(Some(selected));
                    list.set_selection(None);
                }
            }
        });
        let order = computed(move || -> Rc<[MessageId]> {
            let ids = |rows: &Vec<Rc<MessageSummary>>| rows.iter().map(|row| row.id).collect();
            if grouped.with(Option::is_some) {
                grouped_rows.with(ids)
            } else {
                visible.with(ids)
            }
        });
        // Once the message being read is dealt with, the desktops go on with
        // the one beside it, and a phone goes back to the list. With nothing
        // open, the desktops show the first loaded message, so the reader
        // pane has content without an extra click. Either way it is marked
        // as auto-selected: unread mail is not silently marked read until
        // the person selects it.
        let trail = stored(None::<Trail>);
        effect(move || {
            let rows = order.get();
            let here = source.get();
            let open = detached
                .with(|open| open.as_ref().map(|open| open.id))
                .or_else(|| selection.get());
            if let Some(open) = open {
                trail.with(|trail| {
                    // Its row can go before it is closed: its place is known
                    // from the rows until then.
                    let listed = rows.contains(&open);
                    if listed || trail.as_ref().is_none_or(|trail| trail.open != open) {
                        // One reached from a listed message, as through its
                        // conversation, leads back to that one.
                        let last = trail.take().filter(|last| !listed && last.source == here);
                        *trail = Some(match last {
                            Some(last) => Trail {
                                from: Some(last.from.unwrap_or(last.open)),
                                open,
                                ..last
                            },
                            None => Trail {
                                source: here,
                                rows,
                                open,
                                from: None,
                            },
                        });
                    }
                });
                return;
            }
            let dealt_with = gone.replace(None);
            let trail = trail
                .replace(None)
                .filter(|trail| Some(trail.open) == dealt_with && trail.source == here);
            if !is_desktop() {
                if trail.is_some() && untracked(|| nav.columns()) == ColumnVisibility::DetailOnly {
                    nav.show_message_list();
                }
                return;
            }
            if list.mail_list_only() || nav.pending_message().is_some() {
                return;
            }
            // Opening a message can fetch the complete original, which
            // removes it from a "missing" search. Do not walk the whole
            // result set downloading mail just by showing the reader pane.
            // A server search also only requested headers. Reading its
            // first result must be a separate choice.
            let manual = here
                .query()
                .is_some_and(|query| query.remote || query.criteria.local_original == Some(false));
            if manual {
                return;
            }
            let next = trail.and_then(|trail| {
                let shown: HashSet<_> = rows.iter().copied().collect();
                trail.neighbour(|id| {
                    id != trail.open
                        && shown.contains(&id)
                        && !taken.with(|taken| taken.contains(&id))
                })
            });
            let next = next.or_else(|| visible.with(|rows| rows.first().map(|row| row.id)));
            let Some(id) = next else {
                return;
            };
            batch(|| {
                auto_selected.set(true);
                if visible.with_untracked(|rows| rows.iter().any(|row| row.id == id)) {
                    selection.set(Some(id));
                } else {
                    detached.set(
                        grouped_rows
                            .with_untracked(|rows| rows.iter().find(|row| row.id == id).cloned()),
                    );
                }
            });
        });
        effect(move || {
            let Some(target) = nav.pending_message() else {
                return;
            };
            if nav.active() != Tab::Mail || jump.loading() {
                return;
            }
            if let Some(error) = jump.error() {
                nav.clear_pending_message();
                store.report("mail.reader.failed", error);
                return;
            }
            let Some(row) = jump.get().filter(|row| row.id == target) else {
                return;
            };
            batch(|| {
                list.batch.clear();
                if search.get_untracked().is_some() {
                    list.set_search(None);
                }
                draft.set(String::new());
                list.read_summary(row.clone());
                nav.clear_pending_message();
                if list.mail_list_only() {
                    scroll_target.set(Some(target));
                    nav.open_reader(target, message_subject(&row));
                } else {
                    scroll_target.set(selection.get_untracked());
                    nav.show_message();
                }
            });
        });
        // Warm the in-memory body cache for the top rows and immediate neighbors
        // of the selected message via a single background queue.
        effect(move || {
            let selected_id = selection.get();
            let targets = visible.with(|rows| {
                let mut ids = Vec::new();
                for row in rows.iter().take(3) {
                    ids.push((row.id, row.size));
                }
                if let Some(id) = selected_id
                    && let Some(idx) = rows.iter().position(|row| row.id == id)
                {
                    let start = idx.saturating_sub(1);
                    let end = idx.saturating_add(3).min(rows.len());
                    for row in rows.get(start..end).into_iter().flatten() {
                        if !ids.iter().any(|(id, _)| *id == row.id) {
                            ids.push((row.id, row.size));
                        }
                    }
                }
                ids
            });
            store.prefetch_bodies(targets);
        });
        list
    }

    /// Reads a press on the row of message `id`, the `clicks`th in a row.
    /// Phones and tablets count taps too; there each is its own.
    fn row_press(self, id: MessageId, clicks: u32) -> RowPress {
        if !is_desktop() {
            return RowPress::Single;
        }
        if clicks < 2 {
            self.first_click.replace(Some(id));
            RowPress::Single
        } else if self.first_click.get() != Some(id) {
            RowPress::Stray
        } else if clicks == 2 {
            RowPress::Double
        } else {
            RowPress::Single
        }
    }

    fn mail_list_only(self) -> bool {
        self.layout.is_some_and(ColumnLayout::mail_list_only)
    }

    /// Whether the person is picking messages (tracked).
    pub(super) fn picking(self) -> bool {
        self.batch.active.get()
    }

    /// Whether the list shows what a search found (tracked).
    pub(super) fn searching(self) -> bool {
        self.search.with(Option::is_some)
    }

    /// One step back within the list: out of picking messages, else out of
    /// the search.
    pub(super) fn step_back(self) {
        if self.batch.active.get_untracked() {
            self.batch.clear();
        } else {
            batch(|| {
                self.draft.set(String::new());
                self.set_search(None);
            });
        }
    }

    /// Back from the list to the mailboxes; picked rows are let go.
    pub(super) fn back_to_mailboxes(self, nav: Nav) {
        batch(|| {
            self.batch.clear();
            nav.show_mailboxes();
        });
    }

    fn with_page<T>(self, f: impl FnOnce(Option<&Page>) -> T) -> T {
        self.displayed.with(|page| f(page.as_deref()))
    }

    fn set_selection(self, id: Option<MessageId>) {
        batch(|| {
            self.detached.set(None);
            self.scroll_target.set(None);
            self.auto_selected.set(false);
            self.selection.set(id);
        });
    }

    /// Opens message `id` in the reading pane as a press on its row does;
    /// one the rows no longer hold opens by itself, once found.
    fn open_row(self, store: Store, nav: Nav, id: MessageId) {
        let row = self
            .visible
            .with_untracked(|rows| rows.iter().find(|row| row.id == id).cloned());
        match row {
            Some(_) => batch(|| {
                nav.clear_pending_message();
                self.set_selection(Some(id));
                nav.show_message();
            }),
            None => {
                spawn(async move {
                    match store.message_summary(id).await {
                        Ok(message) => batch(|| {
                            nav.clear_pending_message();
                            self.read_summary(Rc::new(message));
                            nav.show_message();
                        }),
                        Err(error) => store.report("notifications.message_action", error),
                    }
                });
            }
        }
    }

    fn read_summary(self, message: Rc<MessageSummary>) {
        let loaded = self
            .visible
            .with_untracked(|rows| rows.iter().any(|row| row.id == message.id));
        batch(|| {
            self.set_selection(loaded.then_some(message.id));
            if !loaded {
                self.detached.set(Some(message));
            }
        });
    }

    fn set_search(self, term: Option<Rc<Run>>) {
        let repeat = term.as_ref().is_some_and(|term| term.query.remote)
            && self.search.get_untracked() == term;
        if repeat && self.page.loading() {
            return;
        }
        batch(|| {
            self.set_selection(None);
            self.batch.clear();
            self.limit.set(PAGE_SIZE);
            self.revoked.set(None);
            self.search.set(term);
            if repeat {
                // Resetting the limit alone can look like pagination when
                // the server returned fewer matches than a full page.
                self.page.refetch();
            }
        });
    }

    fn retry_page(self) {
        if !self.page.loading() {
            batch(|| {
                // A server retry must start before any local-only cursor,
                // including one reached after several pages offline.
                if self.source.with_untracked(Source::remote) {
                    self.limit.set(PAGE_SIZE);
                }
                self.page.refetch();
            });
        }
    }

    /// A preview refresh can start during a press. Keep paging available
    /// while the displayed prefix already covers the requested depth.
    fn can_load_more(self) -> bool {
        if self.source.with(Source::remote) && self.page.loading() {
            return false;
        }
        self.with_page(|page| {
            page.is_some_and(|page| {
                page.more
                    && (page.remote == RemoteSearch::NotRequested || self.blocked.get().is_none())
                    && (!self.page.loading() || page.limit == self.limit.get())
            })
        })
    }

    /// Whether the rows after the displayed ones are on their way, which a
    /// refresh of the displayed ones is not.
    fn loading_more(self) -> bool {
        self.page.loading()
            && self.with_page(|page| {
                page.is_some_and(|page| page.more && page.limit < self.limit.get())
            })
    }

    fn load_more(self) {
        if self.can_load_more() {
            self.limit
                .update(|limit| *limit = limit.saturating_add(PAGE_SIZE));
        }
    }

    /// Chooses the split-inbox category the unified inbox lists; `None`
    /// returns to the whole inbox.
    fn set_inbox_category(self, category: Option<MailCategory>) {
        if self.inbox_category.get_untracked() == category {
            return;
        }
        batch(|| {
            self.set_selection(None);
            self.batch.clear();
            self.limit.set(PAGE_SIZE);
            self.inbox_category.set(category);
        });
    }

    fn set_filter(self, kind: Filter) {
        if self.filter.get_untracked() == kind {
            return;
        }
        let keep_selection = self.selection.get_untracked().is_some_and(|id| {
            self.visible
                .with_untracked(|rows| rows.iter().any(|row| row.id == id && kind.matches(row)))
        });
        batch(|| {
            if !keep_selection {
                self.set_selection(None);
            }
            self.batch.clear();
            self.filter.set(kind);
        });
    }

    pub(super) fn selected(self) -> Memo<Option<Rc<MessageSummary>>> {
        computed(move || self.open())
    }

    /// The message open from the list, listed still or not (tracked).
    fn open(self) -> Option<Rc<MessageSummary>> {
        if let Some(message) = self.detached.get() {
            return Some(message);
        }
        let id = self.selection.get()?;
        self.find(id).or_else(|| {
            // Until a page that no longer lists it decides whether it stays
            // open, the reader keeps it.
            self.displayed
                .with(Option::is_some)
                .then(|| self.reading.get())
                .flatten()
                .map(|read| read.row)
                .filter(|row| row.id == id)
        })
    }

    /// The listed message `id`, in a folded section too (tracked).
    fn find(self, id: MessageId) -> Option<Rc<MessageSummary>> {
        let known = |rows: &Vec<Rc<MessageSummary>>| rows.iter().find(|row| row.id == id).cloned();
        self.visible.with(known).or_else(|| self.pinned.with(known))
    }

    /// What a triage command acts on while no reader takes it: the picked
    /// messages, else the one open beside the list, in the pane of `split`
    /// in focus (tracked). A compact width and the list layout show the list
    /// alone: what was read before is out of sight, and never meant.
    fn triage_targets(self, split: Option<ReaderSplit>) -> Vec<Rc<MessageSummary>> {
        if self.batch.active.get() {
            return self.batch.messages(self);
        }
        if ui::is_compact() || self.mail_list_only() {
            return Vec::new();
        }
        match split.and_then(ReaderSplit::focused_beside) {
            Some(id) => self.find(id),
            None => self.open(),
        }
        .into_iter()
        .collect()
    }
}

async fn load(
    store: Store,
    source: Source,
    limit: u32,
    previous: Option<&Page>,
    local: bool,
    revoked: Signal<Option<Source>>,
) -> Result<Page, Message> {
    let previous = previous.filter(|page| {
        page.remote == RemoteSearch::NotRequested || source.blocked(store, revoked).is_none()
    });
    let asked = limit;
    let mut rows = previous.map_or_else(Vec::new, |page| page.rows.clone());
    let prefix = rows.len();
    let remaining = limit
        .saturating_add(1)
        .saturating_sub(u32::try_from(prefix).unwrap_or(u32::MAX));
    match &source {
        Source::Empty(_) => {}
        Source::Search(..) | Source::SmartFolder(..) => {
            let mut remote =
                previous.map_or(RemoteSearch::NotRequested, |page| page.remote.clone());
            let limit = usize::try_from(limit).unwrap_or(usize::MAX);
            let need = u32::try_from(limit.saturating_sub(prefix)).unwrap_or(u32::MAX);
            if need == 0 {
                let next = previous.and_then(|page| page.next.clone());
                rows.truncate(limit);
                return Ok(Page {
                    source,
                    limit: asked,
                    rows,
                    more: next.is_some(),
                    next,
                    remote,
                });
            }
            let Some(run) = source.run() else {
                return Ok(Page {
                    source,
                    limit: asked,
                    rows: Vec::new(),
                    more: false,
                    next: None,
                    remote,
                });
            };
            let mut search = run.query.clone();
            // A failed page may have more local matches. Continuing on
            // the server from that cursor would skip newer server matches.
            if local
                || previous.is_some_and(|page| page.remote != RemoteSearch::Complete)
                || source.blocked(store, revoked).is_some()
            {
                search.remote = false;
            }
            let cursor = previous.and_then(|page| page.next.clone());
            if prefix > 0 && cursor.is_none() {
                return Ok(Page {
                    source,
                    limit: asked,
                    rows,
                    more: false,
                    next: None,
                    remote,
                });
            }
            search.limit = need;
            search.cursor = cursor;
            let next = loop {
                let response = run.page(store, search.clone()).await;
                // The worker can observe a new destination while reconnecting
                // before the account event reaches this view. Retrying or
                // paging must stay local until the user chooses again.
                if search.remote
                    && matches!(search.scope, SearchScope::Account(_))
                    && response.as_ref().is_ok_and(|page| {
                        matches!(&page.remote, RemoteSearch::Failed(error)
                            if error.kind == FailureKind::Conflict)
                    })
                {
                    revoked.set(Some(source.clone()));
                }
                // Settings can change while the server is answering. Do
                // not mix a previous provider's page with the new mailbox.
                let declined = previous.is_some()
                    && response
                        .as_ref()
                        .is_ok_and(|page| page.remote == RemoteSearch::NotRequested);
                if search.remote && (source.blocked(store, revoked).is_some() || declined) {
                    search.remote = false;
                    search.limit = u32::try_from(limit).unwrap_or(u32::MAX);
                    search.cursor = None;
                    rows.clear();
                    remote = RemoteSearch::NotRequested;
                    continue;
                }
                let result = response?;
                // An unavailable server on any page leaves a gap until
                // the whole displayed prefix is read again.
                if !matches!(remote, RemoteSearch::Failed(_)) {
                    remote = result.remote;
                }
                if result.messages.is_empty() {
                    break result.next;
                }
                rows.extend(result.messages.into_iter().map(Rc::new));
                let next = result.next;
                if search.remote || rows.len() >= limit || next.is_none() {
                    break next;
                }
                let remaining = u32::try_from(limit.saturating_sub(rows.len())).unwrap_or(u32::MAX);
                if remaining == 0 {
                    break next;
                }
                search.limit = remaining;
                search.cursor = next;
            };
            let more = next.is_some();
            rows.truncate(limit);
            return Ok(Page {
                source,
                limit: asked,
                rows,
                more,
                next,
                remote,
            });
        }
        Source::Mailbox(scope) => {
            let before = rows.last().map(|row| row.id);
            append_page(store, *scope, before, remaining, &mut rows).await?;
        }
        Source::Archives(sources) => {
            // A cursor belongs to its folder. Merge only the suffix beyond
            // the displayed prefix, retaining the engine's date/id order.
            for &archive in sources.iter() {
                let before = rows
                    .iter()
                    .take(prefix)
                    .rev()
                    .find(|r| r.mailbox == archive.id())
                    .map(|r| r.id);
                append_page(store, archive.scope(), before, remaining, &mut rows).await?;
            }
            if let Some(suffix) = rows.get_mut(prefix..) {
                suffix.sort_unstable_by_key(|row| Reverse((row.date, row.id)));
            }
        }
    }
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let more = rows.len() > limit;
    rows.truncate(limit);
    Ok(Page {
        source,
        limit: asked,
        rows,
        more,
        next: None,
        remote: RemoteSearch::NotRequested,
    })
}

async fn append_page(
    store: Store,
    scope: MessageScope,
    mut before: Option<MessageId>,
    mut remaining: u32,
    rows: &mut Vec<Rc<MessageSummary>>,
) -> Result<(), Message> {
    while remaining > 0 {
        let size = remaining.min(500);
        let next = store.messages(scope, before, size).await?;
        let full = u32::try_from(next.len()) == Ok(size);
        before = next.last().map(|row| row.id);
        rows.extend(next.into_iter().map(Rc::new));
        if !full {
            break;
        }
        remaining -= size;
    }
    Ok(())
}

/// Whether the mail itself shows, with no other tab in front and no page
/// over it (tracked): only then do its keys act.
pub(super) fn mail_shown(nav: Nav) -> impl Fn() -> bool + Copy + 'static {
    let over = (!is_desktop()).then(crate::pages::provide_over_pages);
    move || {
        nav.active() == Tab::Mail
            && over.is_none_or(|over| !over.open() && nav.standalone_page().is_none())
    }
}

pub(super) fn mailbox(store: Store, nav: Nav, list: MailList, outbox: Signal<bool>) -> AnyElement {
    let extensions = ensure_extensions();
    let draft = list.draft;
    let backfill = computed(move || {
        list.folder.with(|folder| {
            let folder = folder.as_ref()?;
            store
                .reading_history(folder.account)
                .map(|id| id == folder.id)
        })
    });
    let refresh_busy = signal(false);
    let can_send = move || {
        store
            .accounts()
            .iter()
            .any(|account| account.settings.is_some())
    };
    let default_account = move || {
        if nav.has_account_rail() {
            list.account.get()
        } else {
            None
        }
    };
    let current_query = move || {
        let term = draft.get_untracked();
        let search = list.search.get_untracked();
        let mut query = search
            .as_deref()
            .map(|run| run.query.clone())
            .unwrap_or_else(|| Search {
                scope: default_account().map_or(SearchScope::All, SearchScope::Account),
                criteria: SearchCriteria::default(),
                remote: false,
                limit: PAGE_SIZE,
                cursor: None,
            });
        // The ordinary search field and each new dialog start on device,
        // even if the last submitted criteria included a server.
        query.remote = false;
        let term = term.trim();
        query.criteria.text = (!term.is_empty()).then(|| term.to_owned());
        query
    };
    let submit = move || {
        let query = current_query();
        batch(|| {
            nav.clear_pending_message();
            list.set_search(
                (query.criteria != SearchCriteria::default()).then(|| Rc::new(Run::local(query))),
            );
        });
    };
    let editing_search = signal(false);
    let organizing = signal(None::<OrganizerSection>);
    let search_dialog = dynamic(move || {
        editing_search.get().then(|| {
            untracked(|| {
                use super::search_editor::{self, Editor};
                let apply = Rc::new(move |run: Run| {
                    nav.clear_pending_message();
                    draft.set(run.query.criteria.text.clone().unwrap_or_default());
                    list.filter.set(Filter::All);
                    list.set_search(Some(Rc::new(run)));
                });
                let mode = Editor::Find {
                    initial: Rc::new(current_query()),
                    apply,
                };
                search_editor::dialog(store, mode, move || editing_search.set(false)).into_element()
            })
        })
    });
    let clear = move || {
        batch(|| {
            nav.clear_pending_message();
            draft.set(String::new());
            list.set_search(None);
        });
    };
    let clearable =
        move || draft.with(|value| !value.is_empty()) || list.search.with(Option::is_some);
    let refreshing = move || refresh_busy.get() || list.sync.with(Report::refreshing);
    let can_refresh = move || !refresh_busy.get() && list.sync.with(Report::can_refresh);
    let refresh = move || {
        if can_refresh() {
            list.sync.get_untracked().refresh(store, refresh_busy);
        }
    };
    // Only a pull should reserve space above the rows, never a background sync.
    let pulling = signal(false);
    let on_pull = move || {
        pulling.set(true);
        refresh();
    };
    effect(move || {
        if pulling.get() && !refreshing() {
            pulling.set(false);
        }
    });
    // "Mark all as read" covers the whole place the list shows, the mail
    // never downloaded too, not only the rows loaded. A view across folders
    // keeps no count, so its loaded rows say whether any unread is left.
    let read_scope = move || match list.source.get() {
        Source::Mailbox(scope) => Some(scope),
        Source::Archives(_) | Source::Empty(_) | Source::Search(..) | Source::SmartFolder(..) => {
            None
        }
    };
    let can_mark_read = move || {
        read_scope().is_some_and(|scope| {
            store.can_mark_all_read(scope)
                && (store.scope_unread(scope).is_some()
                    || list.with_page(|page| {
                        page.is_some_and(|page| {
                            page.more || page.rows.iter().any(|row| !row.flags.seen)
                        })
                    }))
        })
    };
    let compact = untracked(|| list.mail_list_only());
    let phone = ui::phone::in_phone_shell();
    let prefs = use_preferences();
    let reviewing = signal(false);
    let pane = Owner::current();
    let mark_read = move || {
        if let Some(scope) = untracked(read_scope) {
            super::mark_all_read(store, vec![scope]);
        }
    };
    let extension_actions =
        extensions.render_slot_with(SlotId::MailboxActions, move || MailboxContext {
            mailbox: SharedString::from(nav.mailbox().key()),
            folder_id: nav.folder(store).map(MailboxId::get),
            account_id: list.account.get().map(AccountId::get),
        });
    let title = move || {
        if let Some(view) = nav.gmail_view() {
            return nsh_core::t!(crate::nav::gmail_view_label(view));
        }
        list.folder.with(|folder| {
            folder.as_ref().map_or_else(
                || match nav.mailbox() {
                    Mailbox::Tag(id) => store
                        .tag(id)
                        .map(|tag| tag.name)
                        .unwrap_or_else(|| nsh_core::t!("mailbox.tag")),
                    Mailbox::SmartFolder(id) => store
                        .saved_search(id)
                        .map(|saved| saved.name)
                        .unwrap_or_else(|| nsh_core::t!("mailbox.smart")),
                    mailbox => nsh_core::t!(mailbox.label()),
                },
                crate::nav::folder_display_name,
            )
        })
    };
    // What the list searches, else how its sync stands and, once it is up
    // to date, whose mail it shows. A phone always says whose: the drawer
    // that says it elsewhere is out of sight there.
    let whose = move || {
        list.account.get().map_or_else(
            || nsh_core::t!("mail.all_accounts"),
            |id| store.folder_account_address(id),
        )
    };
    let subtitle = move || match list.source.get() {
        Source::Search(..) | Source::SmartFolder(..) => coverage::subtitle(store, list),
        _ if phone => whose(),
        _ => match list.sync.with(Report::behind) {
            Some(Behind::Paused) => nsh_core::t!("mail.sync_paused"),
            Some(Behind::Incomplete) => nsh_core::t!("mail.sync_incomplete"),
            Some(Behind::Syncing) => nsh_core::t!("mail.syncing"),
            None => whose(),
        },
    };
    // A phone's list keeps two commands in its bar; the rest are in a menu.
    let phone_header = |extension_actions: AnyElement| {
        let more = ui::trailing_menu(ui::phone::bar_menu_trigger(tr("phone.list_menu")))
            .child(
                ui::menu_item(Some(Icon::Refresh), tr("mail.refresh"), refresh)
                    .disabled(move || !can_refresh()),
            )
            .child(
                ui::menu_item(Some(Icon::MailCheck), tr("mail.mark_all_read"), mark_read)
                    .disabled(move || !can_mark_read()),
            )
            .child(when(
                move || offline_folder(list).is_some(),
                move || super::offline::folder_item(move || offline_folder(list), || false),
            ))
            .child(ui::menu_item(
                Some(Icon::Outbox),
                tr("mail.outbox"),
                move || outbox.set(true),
            ))
            .child(groups::layout_section(list, prefs));
        let bar = ui::phone::top_bar(
            ui::phone::bar_button(|| (Icon::Menu, None), tr("mail.mailboxes"))
                .on_press(move || nav.show_mailboxes()),
            ui::phone::bar_title(title, Some(Rc::new(subtitle))),
            view()
                .flex_row()
                .items_center()
                .child(extension_actions)
                .child(batch::select_button(list))
                .child(more),
        );
        view()
            .child(bar.style_when(move || list.batch.active.get(), |s| s.hidden()))
            .child(when(list.batch.active, move || batch::phone_bar(list)))
            .into_element()
    };
    // Keep the same command spacing and wrap behavior as the reader.
    let wide_actions = |extension_actions: AnyElement| {
        ui::reader::toolbar_group()
            .flex_wrap()
            .justify_end()
            .min_w(px(0.0))
            .flex_shrink(1.0)
            .child(batch::select_button(list))
            .child(groups::layout_menu(list, prefs))
            .child(list.layout.map(|layout| {
                let (glyph, label) = if compact {
                    (Icon::PanelLeft, "mail.layout_split")
                } else {
                    (Icon::List, "mail.layout_list")
                };
                ui::header_button(glyph, label, || false).on_press(move || {
                    batch(|| {
                        list.batch.clear();
                        list.set_selection(None);
                        layout.set_mail_list_only(!compact);
                    });
                })
            }))
            .child(
                ui::header_button(Icon::MailCheck, "mail.mark_all_read", || false)
                    .disabled(move || !can_mark_read())
                    .on_press(mark_read),
            )
            .child(
                ui::header_button(Icon::Refresh, "mail.refresh", refreshing)
                    .disabled(move || !can_refresh())
                    .on_press(refresh),
            )
            .child((!is_desktop()).then(|| {
                ui::header_button(Icon::Outbox, "mail.outbox", || false)
                    .on_press(move || outbox.set(true))
            }))
            // The desktops write from the sidebar and the rail.
            .child((!is_desktop()).then(|| {
                ui::header_button(Icon::Compose, "mail.compose", || false)
                    .disabled(move || !can_send())
                    .on_press(move || nav.open_compose(ComposeRequest::New))
            }))
            .child(extension_actions)
    };
    let extension_actions = extension_actions.into_element();
    let search_handle = element_ref();
    if let Some(targets) = use_context::<MailTargets>() {
        let shown = mail_shown(nav);
        let split = use_context::<MailWorkspace>().map(|ws| ws.split);
        targets.set_list(ListTarget {
            in_front: Rc::new(move || {
                shown()
                    && if ui::is_compact() {
                        nav.columns() == ColumnVisibility::DoubleColumn
                    } else {
                        is_desktop() || nav.columns() != ColumnVisibility::DetailOnly
                    }
            }),
            search: Rc::new(move || search_handle.focus()),
            advanced_search: Rc::new(move || editing_search.set(true)),
            organize: Rc::new(move |section| organizing.set(Some(section))),
            can_sync: Rc::new(can_refresh),
            sync: Rc::new(refresh),
            triage: TriageTarget {
                label: Rc::new(move |action| match action {
                    TriageAction::Review => {
                        (!store.screened_senders().is_empty()).then_some("triage.screen.review")
                    }
                    TriageAction::Junk => {
                        batch::junk_label(store, prefs, list.triage_targets(split))
                    }
                    action => super::message_actions::triage_label(
                        store,
                        action,
                        &owned(&list.triage_targets(split)),
                    ),
                }),
                run: Rc::new(move |action| {
                    let targets = untracked(|| list.triage_targets(split));
                    match action {
                        TriageAction::Review => reviewing.set(true),
                        TriageAction::Junk => {
                            let junk =
                                untracked(|| batch::junk_label(store, prefs, targets.clone()))
                                    == Some("mail.reader.mark_junk");
                            list.batch.clear();
                            batch::act(
                                store,
                                list,
                                prefs,
                                pane,
                                targets,
                                batch::Action::Junk(junk),
                            );
                        }
                        action => {
                            super::message_actions::run_triage(store, action, &owned(&targets));
                        }
                    }
                }),
            },
        });
    }
    let search = ui::search_with_ref(
        "mail.search_label",
        draft,
        clearable,
        submit,
        clear,
        search_handle,
    );
    let bars = ui::phone::Bars::current();
    let mut extension_actions = Some(extension_actions);
    if let Some(slot) = ui::phone::BarSlot::current() {
        slot.fill(native_bar(NativeCommands {
            title: Rc::new(title),
            subtitle: Rc::new(subtitle),
            open_drawer: Rc::new(move || nav.show_mailboxes()),
            sync: Rc::new(refresh),
            can_sync: Rc::new(can_refresh),
            mark_read: Rc::new(mark_read),
            can_mark_read: Rc::new(can_mark_read),
            open_outbox: Rc::new(move || outbox.set(true)),
            list,
            prefs,
        }));
    }
    let column = ui::pane(PaneSurface::Mailbox, title);
    let column = if bars.is_some() {
        column.untitled()
    } else if phone {
        column.phone_bar(phone_header(
            extension_actions
                .take()
                .unwrap_or_else(|| view().into_element()),
        ))
    } else {
        column
            .subtitle(subtitle)
            .actions(wide_actions(
                extension_actions
                    .take()
                    .unwrap_or_else(|| view().into_element()),
            ))
            .back("nav.back", move || list.back_to_mailboxes(nav))
    };
    let above = view()
        .child(
            ui::list_tools()
                .child(
                    view()
                        .flex_row()
                        .gap_1()
                        .items_center()
                        .child(view().flex_1().min_w(px(0.0)).child(search))
                        .child(
                            ui::icon_button(Icon::SlidersHorizontal, "mail.advanced.title")
                                .on_press(move || editing_search.set(true)),
                        )
                        .child(
                            ui::icon_button(Icon::ListChecks, "organizer.title")
                                .on_press(move || organizing.set(Some(OrganizerSection::Tasks))),
                        ),
                )
                .child(when(
                    move || {
                        list.search.with(|query| {
                            query.as_deref().is_some_and(|run| {
                                let query = &run.query;
                                if query.remote {
                                    return false;
                                }
                                let mut criteria = query.criteria.clone();
                                criteria.text = None;
                                criteria != SearchCriteria::default()
                                    || query.scope
                                        != default_account()
                                            .map_or(SearchScope::All, SearchScope::Account)
                            })
                        })
                    },
                    move || ui::caption(tr("mail.advanced.active")),
                ))
                .child(when(
                    move || gmail_categories_available(store, list),
                    move || category_bar(store, nav, list),
                ))
                .child(when(
                    move || inbox_categories_available(nav, list, prefs),
                    move || inbox_category_bar(list),
                ))
                .child(filter_pills(store, nav, list)),
        )
        .child(recovery::strip(store, nav, list.sync))
        .child(coverage::notice(list))
        .child(
            extensions.render_slot_with(SlotId::MailboxBanner, move || MailboxContext {
                mailbox: SharedString::from(nav.mailbox().key()),
                folder_id: nav.folder(store).map(MailboxId::get),
                account_id: list.account.get().map(AccountId::get),
            }),
        )
        .child(super::mail::screening::strip(
            store,
            move || list.inbox.get(),
            reviewing,
        ));
    // Floating bars: the rows pass under what stands over them, which the
    // rows are laid out clear of once it is measured.
    let (above, floating) = match bars {
        None => (Some(above), None),
        Some(bars) => {
            let above = above
                .child(extension_actions)
                .child(when(
                    move || list.grouped.with(Option::is_none),
                    move || pins::heading(list, prefs),
                ))
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .pt_safe_area()
                .pointer_events(PointerEvents::BoxNone)
                .on_layout(move |bounds: &Bounds<Points>| {
                    bars.top.set(bounds.size.height.0);
                });
            (None, Some(bars.over_edge(above, nsh_core::ScrollEdge::Top)))
        }
    };
    let floats = bars.is_some();
    column.content(
        view()
            .relative()
            .flex_1()
            .min_h(px(0.0))
            // Select All is the list's again.
            .on_touch(move |event: &TouchEvent| {
                if event.phase == TouchPhase::Start {
                    nav.set_pressed_in_reader(false);
                }
            })
            .child(above)
            .child(search_dialog)
            .child(organizer::dialog(store, nav, list, organizing))
            .child(super::mail::screening::review_dialog(store, nav, reviewing))
            .child((!phone).then(|| batch::controls(store, nav, list)))
            .child(dynamic(move || {
                let grouped = list.grouped.get();
                Some(untracked(|| match grouped {
                    Some((scope, layout)) => groups::groups(
                        groups::Place {
                            store,
                            nav,
                            list,
                            prefs,
                            pane,
                            scope,
                            layout,
                            compact,
                            fetching: backfill,
                        },
                        pulling,
                        on_pull,
                    )
                    .into_element(),
                    None => view()
                        .flex_1()
                        .min_h(px(0.0))
                        .child((!floats).then(|| pins::heading(list, prefs)))
                        .child(results(
                            store, nav, list, compact, backfill, pulling, on_pull,
                        ))
                        .into_element(),
                }))
            }))
            .child(floating)
            .child(phone.then(|| {
                when(
                    move || !list.batch.active.get(),
                    move || {
                        ui::phone::compose_button("mail.compose")
                            .disabled(move || !can_send())
                            .on_press(move || nav.open_compose(ComposeRequest::New))
                    },
                )
            }))
            .child(phone.then(|| batch::controls(store, nav, list))),
    )
}

// Never turn a category, smart folder or unified inbox into a download of
// an entire underlying mailbox. These views can still download a selection.
fn offline_folder(list: MailList) -> Option<MailboxId> {
    match list.source.get() {
        Source::Mailbox(MessageScope::Mailbox(id)) => Some(id),
        _ => None,
    }
}

/// What a phone's list does from iOS's own navigation bar.
struct NativeCommands {
    title: Rc<dyn Fn() -> String>,
    subtitle: Rc<dyn Fn() -> String>,
    open_drawer: Rc<dyn Fn()>,
    sync: Rc<dyn Fn()>,
    can_sync: Rc<dyn Fn() -> bool>,
    mark_read: Rc<dyn Fn()>,
    can_mark_read: Rc<dyn Fn() -> bool>,
    open_outbox: Rc<dyn Fn()>,
    list: MailList,
    prefs: crate::store::Preferences,
}

/// The list's bar as the system draws it: its buttons and its menu, or,
/// while messages are picked, the way out and all of them at once.
fn native_bar(commands: NativeCommands) -> ui::phone::NativeBar {
    use nsh_core::element::{desktop::MenuItem, header::HeaderItem};
    let offline = super::offline::Offline::ensure();
    let NativeCommands {
        title,
        subtitle,
        open_drawer,
        sync,
        can_sync,
        mark_read,
        can_mark_read,
        open_outbox,
        list,
        prefs,
    } = commands;
    let picking = move || list.batch.active.get();
    let call = |command: &Rc<dyn Fn()>| {
        let command = Rc::clone(command);
        move || command()
    };
    ui::phone::NativeBar {
        title: Rc::new(move || {
            if picking() {
                batch::picked_title(list)
            } else {
                title()
            }
        }),
        subtitle: Some(Rc::new(
            move || {
                if picking() { String::new() } else { subtitle() }
            },
        )),
        leading: Rc::new(move || {
            vec![if picking() {
                HeaderItem::symbol("xmark")
                    .key("mail-pick-done")
                    .label(nsh_core::t!("mail.batch.done"))
                    .disabled(list.batch.busy.get())
                    .on_press(move || list.batch.clear())
            } else {
                HeaderItem::symbol("line.3.horizontal")
                    .key("mail-drawer")
                    .label(nsh_core::t!("mail.mailboxes"))
                    .on_press(call(&open_drawer))
            }]
        }),
        trailing: Rc::new(move || {
            if picking() {
                return vec![
                    HeaderItem::new(batch::pick_all_label(list))
                        .key("mail-pick-all")
                        .disabled(list.batch.busy.get() || list.visible.with(Vec::is_empty))
                        .on_press(move || batch::pick_all(list)),
                ];
            }
            let mut menu = vec![
                MenuItem::new(nsh_core::t!("mail.refresh"))
                    .symbol("arrow.clockwise")
                    .disabled(!can_sync())
                    .on_select(call(&sync)),
                MenuItem::new(nsh_core::t!("mail.mark_all_read"))
                    .symbol("envelope.open")
                    .disabled(!can_mark_read())
                    .on_select(call(&mark_read)),
                MenuItem::new(nsh_core::t!("mail.outbox"))
                    .symbol("tray.and.arrow.up")
                    .on_select(call(&open_outbox)),
            ];
            if let Some(mailbox) = offline_folder(list) {
                menu.push(
                    MenuItem::new(nsh_core::t!("mail.offline.open"))
                        .symbol("arrow.down.circle")
                        .on_select(move || offline.folder(mailbox)),
                );
            }
            if list.inbox.get() {
                menu.push(
                    MenuItem::submenu(
                        nsh_core::t!("triage.layout.title"),
                        groups::LAYOUTS.map(|(layout, label)| {
                            MenuItem::new(nsh_core::t!(label))
                                .checked(prefs.inbox_layout() == layout)
                                .on_select(move || prefs.set_inbox_layout(layout))
                        }),
                    )
                    .inline(true),
                );
            }
            let mut items = Vec::with_capacity(2);
            items.push(
                HeaderItem::symbol("ellipsis")
                    .key("mail-more")
                    .label(nsh_core::t!("phone.list_menu"))
                    .menu(menu),
            );
            if list.grouped.with(Option::is_none) {
                items.push(
                    HeaderItem::symbol("checkmark.circle")
                        .key("mail-pick")
                        .label(nsh_core::t!("mail.batch.select"))
                        .disabled(list.batch.busy.get() || list.visible.with(Vec::is_empty))
                        .on_press(move || batch::start_picking(list)),
                );
            }
            items
        }),
    }
}

/// Whether the open folder is a Gmail inbox whose categories can be
/// browsed.
fn gmail_categories_available(store: Store, list: MailList) -> bool {
    list.folder.with(|folder| {
        folder.as_ref().is_some_and(|folder| {
            folder.role == MailboxRole::All
                && store
                    .folder_support(folder.account)
                    .is_some_and(|support| support.labels)
        })
    })
}

/// One category chip: the quiet pill, or the current one filled solid.
fn category_chip(
    glyph: Icon,
    label: &'static str,
    current: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let ink = move || {
        if current() {
            nsh_base::theme().background
        } else {
            nsh_base::theme().muted_foreground
        }
    };
    let chip = nsh_base::button()
        .flex_row()
        .items_center()
        .justify_center()
        .gap_1p5()
        .h(px(30.0))
        .min_w(px(30.0))
        .rounded_full()
        .selected(current)
        .accessibility_label(move || Some(SharedString::from(tr(label)())))
        .focus_visible(|s| {
            s.ring(RING_WIDTH)
                .ring_color(move || nsh_base::theme().ring)
        })
        .style_when(current, |s| s.px_3())
        .bg(move || {
            if current() {
                nsh_base::theme().foreground
            } else {
                nsh_base::theme()
                    .color("pill")
                    .unwrap_or(nsh_base::theme().muted)
            }
        })
        .hover(|s| {
            s.bg(move || {
                if current() {
                    nsh_base::theme().foreground.opacity(0.9)
                } else {
                    nsh_base::theme().secondary
                }
            })
        })
        .active(|s| {
            s.bg(move || {
                if current() {
                    nsh_base::theme().foreground.opacity(0.8)
                } else {
                    nsh_base::theme().secondary
                }
            })
        })
        .on_press(on_press)
        .child(ui::icon(glyph, ui::IconSize::Sm).text_color(ink))
        .child(when(current, move || {
            let label = text(tr(label))
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink);
            if reduced {
                label.into_element()
            } else {
                ui::cross_fade(label).into_element()
            }
        }));
    ui::settle(chip, reduced)
}

/// The strip a category bar sits in: a narrow column scrolls the chips
/// instead of cutting the last ones; the bar hides the scroll gesture.
fn category_shelf(bar: impl IntoElement) -> impl IntoElement {
    scroll().horizontal().scrollbar(false).child(bar)
}

/// The Gmail category chips: the server's inbox tabs, ending with all mail.
fn category_bar(store: Store, nav: Nav, list: MailList) -> impl IntoElement {
    let folder = move || list.folder.with(|folder| folder.as_ref().map(|f| f.id));
    let chips = [
        (Some(GmailView::Personal), "mail.gmail.personal"),
        (Some(GmailView::Updates), "mail.gmail.updates"),
        (Some(GmailView::Promotions), "mail.gmail.promotions"),
        (Some(GmailView::Social), "mail.gmail.social"),
        (Some(GmailView::Forums), "mail.gmail.forums"),
        (None, "mailbox.all"),
    ];
    let order = chips.map(|(view, _)| view);
    let bar = view()
        .flex_row()
        .items_center()
        .gap_1()
        .children(chips.into_iter().map(|(view, label)| {
            let current = move || {
                folder().is_some_and(|id| nav.folder(store) == Some(id)) && nav.gmail_view() == view
            };
            let glyph = view.map_or(Icon::Mail, crate::nav::gmail_view_glyph);
            category_chip(glyph, label, current, move || {
                ui::unfold_rows();
                if let Some(id) = folder() {
                    nav.select_folder_view(id, view);
                }
            })
        }));
    // A sideways wheel or two-finger swipe steps to the neighbouring view.
    ui::turnable(
        view()
            .test_id("gmail-categories")
            .child(category_shelf(bar)),
        true,
        move |way, _| {
            let Some(current) = order.iter().position(|view| *view == nav.gmail_view()) else {
                return;
            };
            let last = order.len().saturating_sub(1);
            let next = if way < 0 {
                current.saturating_sub(1)
            } else if way > 0 {
                current.saturating_add(1).min(last)
            } else {
                current
            };
            if next != current
                && let Some(id) = folder()
                && let Some(target) = order.get(next)
            {
                ui::unfold_rows();
                nav.select_folder_view(id, *target);
            }
        },
    )
}

/// Whether the unified inbox lays its categories out as chips over one
/// list. A category opened as its own place has none: the chips choose
/// within the inbox only.
fn inbox_categories_available(nav: Nav, list: MailList, prefs: Preferences) -> bool {
    prefs.inbox_layout() == InboxLayout::Categories
        && nav.unified_mailbox() == Some(Mailbox::Inbox)
        && list.source.with(|source| {
            matches!(
                source,
                Source::Mailbox(
                    MessageScope::Role(MailboxRole::Inbox)
                        | MessageScope::View(MailView::Category(_))
                )
            )
        })
}

/// The unified inbox's category chips: the split inbox's categories and all
/// mail, each filtering the same list.
fn inbox_category_bar(list: MailList) -> impl IntoElement {
    let chips = [
        (Some(MailCategory::Primary), "mail.gmail.primary"),
        (Some(MailCategory::Updates), "mail.gmail.updates"),
        (Some(MailCategory::Promotions), "mail.gmail.promotions"),
        (Some(MailCategory::Social), "mail.gmail.social"),
        (Some(MailCategory::Forums), "mail.gmail.forums"),
        (None, "mailbox.all"),
    ];
    let order = chips.map(|(category, _)| category);
    let bar = view()
        .flex_row()
        .items_center()
        .gap_1()
        .children(chips.into_iter().map(|(category, label)| {
            let current = move || list.inbox_category.get() == category;
            let glyph =
                category.map_or(Icon::Inbox, |category| Mailbox::Category(category).glyph());
            category_chip(glyph, label, current, move || {
                ui::unfold_rows();
                list.set_inbox_category(category);
            })
        }));
    // A sideways wheel or two-finger swipe steps to the neighbouring category.
    ui::turnable(
        view()
            .test_id("inbox-categories")
            .child(category_shelf(bar)),
        true,
        move |way, _| {
            let Some(current) = order
                .iter()
                .position(|category| *category == list.inbox_category.get())
            else {
                return;
            };
            let last = order.len().saturating_sub(1);
            let next = if way < 0 {
                current.saturating_sub(1)
            } else if way > 0 {
                current.saturating_add(1).min(last)
            } else {
                current
            };
            if next != current
                && let Some(target) = order.get(next)
            {
                ui::unfold_rows();
                list.set_inbox_category(*target);
            }
        },
    )
}

fn filter_pills(store: Store, nav: Nav, list: MailList) -> impl IntoElement {
    let counts = computed(move || {
        // The folder's own count covers mail not loaded yet, and can lag
        // behind what the loaded rows show.
        let in_folder = list
            .source
            .with(|source| match source {
                Source::Mailbox(scope) => store.scope_unread(*scope),
                _ => None,
            })
            .unwrap_or(0);
        list.with_page(|page| {
            let Some(page) = page else {
                return (0_u32, 0_u32);
            };
            let mut unread = 0_u32;
            let mut starred = 0_u32;
            for row in &page.rows {
                if !row.flags.seen {
                    unread = unread.saturating_add(1);
                }
                if row.flags.flagged {
                    starred = starred.saturating_add(1);
                }
            }
            (unread.max(in_folder), starred)
        })
    });
    let items = vec![
        ui::FilterTab {
            value: Filter::All,
            label: "mail.filter.all",
            count: None,
        },
        ui::FilterTab {
            value: Filter::Unread,
            label: "mail.filter.unread",
            count: Some(Rc::new(move || counts.get().0)),
        },
        ui::FilterTab {
            value: Filter::Starred,
            label: "mail.filter.starred",
            count: Some(Rc::new(move || counts.get().1)),
        },
    ];
    ui::filter_bar(
        items,
        ui::ButtonSize::Md,
        move || list.filter.get(),
        move |kind| {
            batch(|| {
                nav.clear_pending_message();
                list.set_filter(kind);
            });
        },
    )
}

/// What follows the last row: the next cached rows, then the older mail the
/// server still holds. A history read locks its account, with the busy
/// indicator shown only in the mailbox being fetched.
fn list_end(store: Store, list: MailList, fetching: Memo<Option<bool>>) -> View {
    let phone = ui::phone::in_phone_shell();
    view()
        .child(when(
            move || {
                // Reaching the end loads more by itself where nothing is
                // filtered out.
                (!phone || list.filter.get() != Filter::All || list.source.with(Source::remote))
                    && list.grouped.with(Option::is_none)
                    && list.with_page(|page| page.is_some_and(|page| page.more))
            },
            move || {
                ui::list_end(ui::load_more_button(
                    move || list.loading_more(),
                    move || !list.can_load_more(),
                    move || list.load_more(),
                ))
            },
        ))
        .child(when(
            move || {
                list.folder
                    .with(|folder| folder.as_ref().is_some_and(|folder| folder.has_older))
                    && list.with_page(|page| {
                        page.is_some_and(|page| {
                            matches!(page.source, Source::Mailbox(MessageScope::Mailbox(_)))
                                && !page.more
                        })
                    })
            },
            move || {
                ui::list_end(
                    ui::more_button("mail.fetch_older", move || fetching.get() == Some(true))
                        .disabled(move || fetching.get().is_some() || list.page.loading())
                        .on_press(move || {
                            if fetching.get_untracked().is_some() {
                                return;
                            }
                            let Some(id) = list
                                .folder
                                .with_untracked(|folder| folder.as_ref().map(|folder| folder.id))
                            else {
                                return;
                            };
                            store.fetch_older(id, PAGE_SIZE, move |answer| {
                                if let Err(error) = answer {
                                    store.report_older_failure(id, error);
                                }
                            });
                        }),
                )
            },
        ))
}

fn results(
    store: Store,
    nav: Nav,
    list: MailList,
    compact: bool,
    fetching: Memo<Option<bool>>,
    pulling: Signal<bool>,
    on_pull: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let populated = computed(move || list.visible.with(|rows| !rows.is_empty()));
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            when(populated, move || {
                rows(store, nav, list, compact, fetching, pulling, on_pull)
            })
            .otherwise(move || {
                let scroller = element_ref();
                ui::phone::under_bars(scroll().element_ref(&scroller), scroller)
                    .flex_1()
                    .refreshing(pulling)
                    .on_refresh(on_pull)
                    .child(view().flex_grow(1.0).child(empty_results(store, nav, list)))
                    .child(list_end(store, list, fetching))
            }),
        )
        .child(when(
            move || {
                populated.get()
                    && !list.page.loading()
                    && list.page.with_error(|error| error.is_some())
            },
            move || retry_strip(move || list.retry_page()),
        ))
}

/// The way to try again under rows that could not be brought up to date,
/// clear of a phone's floating bar.
fn retry_strip(on_retry: impl Fn() + 'static) -> impl IntoElement {
    view()
        .pb(ui::phone::foot_room())
        .child(ui::retry_state("mail.list_failed", on_retry))
}

fn empty_results(store: Store, nav: Nav, list: MailList) -> impl IntoElement {
    let prefs = use_preferences();
    // Compared before it is drawn: a reload that finds the same nothing
    // leaves the buttons, and the focus on them, in place.
    let placeholder = computed(move || {
        if list.page.loading() && list.with_page(|page| page.is_none()) {
            return Placeholder::Loading("mail.loading");
        }
        if list.page.with_error(|error| error.is_some()) {
            return Placeholder::Failed;
        }
        let folded = if list.grouped.with(Option::is_none) && prefs.pinned_folded() {
            list.pinned.with(Vec::len)
        } else {
            0
        };
        if folded > 0 {
            return Placeholder::PinnedFolded {
                count: folded,
                whole: list.filter.get() == Filter::All
                    && !list.with_page(|page| page.is_some_and(|page| page.more)),
            };
        }
        let hidden = list
            .with_page(|page| page.and_then(|page| (!page.rows.is_empty()).then_some(page.more)));
        let filtered = match list.filter.get() {
            Filter::All => None,
            Filter::Unread => Some((Icon::MailCheck, "mail.filter.no_unread")),
            Filter::Starred => Some((Icon::Star, "mail.filter.no_starred")),
        };
        if let (Some(more), Some((glyph, title))) = (hidden, filtered) {
            return Placeholder::Filtered { glyph, title, more };
        }
        match list.source.get() {
            Source::Search(..) | Source::SmartFolder(..) => return Placeholder::NoResults,
            Source::Mailbox(_) | Source::Archives(_) | Source::Empty(_) => {}
        }
        let mailbox = nav.mailbox();
        let account = list.account.get();
        match list.sync.with(Report::behind) {
            Some(Behind::Paused) => {
                return Placeholder::Unsynced {
                    mailbox,
                    title: "mail.sync_paused",
                    hint: "mail.sync_paused_hint",
                };
            }
            Some(Behind::Syncing) if list.sync.with(|report| report.first_sync) => {
                return Placeholder::Loading("mail.fetching");
            }
            Some(Behind::Incomplete) => {
                return Placeholder::Unsynced {
                    mailbox,
                    title: "mail.sync_incomplete",
                    hint: "mail.sync_incomplete_hint",
                };
            }
            // A later round leaves a folder known to be empty as it is; the
            // header tells of the sync.
            Some(Behind::Syncing) | None => {}
        }
        let needs_setup = account.map_or_else(
            || {
                store
                    .accounts()
                    .iter()
                    .all(|account| account.settings.is_none())
            },
            |id| {
                store
                    .folder_support(id)
                    .is_some_and(|support| !support.configured)
            },
        );
        Placeholder::Empty {
            mailbox,
            account,
            needs_setup,
        }
    });
    dynamic(move || match placeholder.get() {
        Placeholder::Loading(message) => ui::loading_state(message).into_element(),
        Placeholder::Failed => {
            ui::retry_state("mail.list_failed", move || list.retry_page()).into_element()
        }
        Placeholder::PinnedFolded { count, whole } => view()
            .flex_1()
            .child(ui::pane_placeholder(
                Icon::Pin,
                tr(if whole {
                    "triage.pinned.only"
                } else {
                    "triage.pinned.only_shown"
                }),
                move || nsh_core::t!("triage.pinned.only_hint", count = count),
            ))
            .child(
                ui::button(Variant::Outline, tr("triage.pinned.show"))
                    .m_2()
                    .self_center()
                    .on_press(move || prefs.set_pinned_folded(false)),
            )
            .into_element(),
        Placeholder::Filtered { glyph, title, more } => view()
            .flex_1()
            .child(ui::pane_placeholder(
                glyph,
                tr(title),
                tr(if more {
                    "mail.filter.more_hint"
                } else {
                    "mail.filter.empty_hint"
                }),
            ))
            .child(
                ui::button(Variant::Outline, tr("mail.filter.show_all"))
                    .m_2()
                    .self_center()
                    .on_press(move || {
                        batch(|| {
                            nav.clear_pending_message();
                            list.set_filter(Filter::All);
                        });
                    }),
            )
            .into_element(),
        Placeholder::NoResults => coverage::empty(store, list).into_element(),
        Placeholder::Unsynced {
            mailbox,
            title,
            hint,
        } => ui::pane_placeholder(mailbox.glyph(), tr(title), tr(hint)).into_element(),
        Placeholder::Empty {
            mailbox,
            account,
            needs_setup,
        } => view()
            .flex_1()
            .child(ui::pane_placeholder(
                mailbox.glyph(),
                tr("mail.empty"),
                tr(if account.is_some() {
                    "mail.folder_empty"
                } else {
                    mailbox.empty_hint()
                }),
            ))
            .child(needs_setup.then(|| {
                ui::button(Variant::Outline, tr("mail.configure"))
                    .m_2()
                    .self_center()
                    .on_press(move || match account {
                        Some(id) => nav.open_account_settings(id),
                        None => nav.open_settings(SettingsSection::Accounts),
                    })
            }))
            .into_element(),
    })
}

/// What a row shows of `message`: whom it is from (or to, in sent mail and
/// drafts), its date, subject and state. Split rows also show the start of the
/// message text with whitespace runs folded. Search can span several folders;
/// follow each result's role and show its account only in cross-account lists.
fn row_data(
    store: Store,
    nav: Nav,
    list: MailList,
    message: &MessageSummary,
    compact: bool,
) -> ui::MessageRowData {
    let searching = list
        .source
        .with(|source| matches!(source, Source::Search(..) | Source::SmartFolder(..)));
    let show_account = list.account.get().is_none()
        || list
            .source
            .with(|source| matches!(source, Source::Search(run) if !matches!(run.query.scope, SearchScope::Account(id) if Some(id) == list.account.get())));
    let sent = if searching {
        store
            .mailboxes()
            .into_iter()
            .find(|folder| folder.id == message.mailbox && folder.account == message.account)
            .is_some_and(|folder| matches!(folder.role, MailboxRole::Sent | MailboxRole::Drafts))
    } else if list.account.get().is_some() {
        list.folder.with_untracked(|folder| {
            folder.as_ref().is_some_and(|folder| {
                matches!(folder.role, MailboxRole::Sent | MailboxRole::Drafts)
            })
        })
    } else {
        matches!(nav.mailbox(), Mailbox::Sent | Mailbox::Drafts)
    };
    let address = if sent {
        message.to.first().or(message.from.as_ref())
    } else {
        message.from.as_ref()
    };
    let preview = if compact {
        None
    } else {
        message.preview.as_deref()
    };
    build_message_row_data(store, message, address, show_account, preview)
}

fn owned(messages: &[Rc<MessageSummary>]) -> Vec<MessageSummary> {
    messages.iter().map(|message| (**message).clone()).collect()
}

pub(super) fn message_subject(message: &MessageSummary) -> SharedString {
    if message.subject.trim().is_empty() {
        SharedString::from(nsh_core::t!("mail.no_subject"))
    } else {
        SharedString::from(message.subject.clone())
    }
}

pub(super) fn message_row_data(
    store: Store,
    message: &MessageSummary,
    address: Option<&Correspondent>,
    show_account: bool,
) -> ui::MessageRowData {
    build_message_row_data(
        store,
        message,
        address,
        show_account,
        message.preview.as_deref(),
    )
}

fn build_message_row_data(
    store: Store,
    message: &MessageSummary,
    address: Option<&Correspondent>,
    show_account: bool,
    preview: Option<&str>,
) -> ui::MessageRowData {
    let correspondent = address.map_or_else(SharedString::default, |address| {
        SharedString::from(
            address
                .name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&address.address)
                .to_owned(),
        )
    });
    let preview = preview
        .map(|preview| preview.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|preview| !preview.is_empty())
        .map(SharedString::from);
    let account = show_account
        .then(|| {
            store
                .accounts()
                .into_iter()
                .find(|account| account.id == message.account)
                .map(|account| SharedString::from(account.label().to_owned()))
        })
        .flatten();
    let junk = message.junk_state() == JunkState::Junk || store.is_junk_folder(message.mailbox);
    // A logo or site icon stands for the sender's domain: never for a
    // recipient, nor on junk.
    let picture = address.and_then(|address| {
        let domain_pictures = message.from.as_ref() == Some(address) && !junk;
        store.avatar(
            &address.address,
            domain_pictures,
            use_preferences().site_icons(),
        )
    });
    let unread = !message.flags.seen;
    let starred = message.flags.flagged;
    let status = match (unread, starred) {
        (true, true) => nsh_core::t!("mail.unread_starred"),
        (true, false) => nsh_core::t!("mail.unread"),
        (false, true) => nsh_core::t!("mail.starred"),
        (false, false) => String::new(),
    };
    let tags = store
        .message_tags(message)
        .into_iter()
        .map(|tag| ui::TagChip {
            name: SharedString::from(tag.name),
            color: ui::hue_color(tag.color),
        })
        .collect();
    let mut status = status;
    for label in [
        message.pinned.then_some("triage.pinned"),
        message.muted.then_some("triage.muted"),
    ]
    .into_iter()
    .flatten()
    {
        if !status.is_empty() {
            status.push_str(" · ");
        }
        status.push_str(&nsh_core::t!(label));
    }
    ui::MessageRowData {
        correspondent,
        avatar_hidden: junk && picture.is_none(),
        picture,
        date: ui::list_date(message.date),
        subject: message_subject(message),
        preview,
        account,
        unread,
        starred,
        pinned: message.pinned,
        muted: message.muted,
        attachment: message.has_attachments == Some(true),
        status: status.into(),
        tags,
    }
}

/// Where a key takes the current row: from it, among so many rows with so
/// many to a screen; `None` stays.
type Go = fn(usize, usize, usize) -> Option<usize>;

/// The keys that move the current message.
const MOVES: [(&str, Go); 6] = [
    ("up", |from, _, _| from.checked_sub(1)),
    ("down", |from, _, _| from.checked_add(1)),
    ("home", |_, _, _| Some(0)),
    ("end", |_, rows, _| rows.checked_sub(1)),
    ("pageup", |from, _, page| Some(from.saturating_sub(page))),
    ("pagedown", |from, rows, page| {
        Some(from.saturating_add(page).min(rows.saturating_sub(1)))
    }),
];

fn rows(
    store: Store,
    nav: Nav,
    list: MailList,
    compact: bool,
    fetching: Memo<Option<bool>>,
    pulling: Signal<bool>,
    on_pull: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let phone = ui::phone::in_phone_shell();
    let list_ref = element_ref();
    let show_top = signal(false);
    effect(move || {
        let Some(id) = list.scroll_target.get() else {
            return;
        };
        // A reader tab or a compact detail pane hides the list. Scroll it
        // when the person returns to the list.
        if nav.active() != Tab::Mail
            || (ui::is_compact() && nav.columns() != nsh_base::ColumnVisibility::DoubleColumn)
        {
            return;
        }
        if let Some(index) = list
            .visible
            .with(|rows| rows.iter().position(|row| row.id == id))
            .and_then(|index| u32::try_from(index).ok())
        {
            list_ref.scroll_to_index(index, nsh_core::geometry::percentage(0.5), px(0.0), false);
            list.scroll_target.set(None);
        }
    });
    let pointer = is_desktop().then(|| ui::PointerSelection::new(list));
    // While a pane beside the main one has the focus, its message is the
    // one marked.
    let split = use_context::<MailWorkspace>().map(|ws| ws.split);
    let selected_at = move |index: usize| {
        list.visible.with(|rows| {
            rows.get(index).is_some_and(|row| {
                if let Some(preview) = pointer.and_then(|p| p.preview(row.id)) {
                    preview
                } else if list.batch.active.get() {
                    list.batch.contains(row.id)
                } else if compact || phone {
                    // The message read is never beside the list.
                    false
                } else if let Some(focused) = split.and_then(ReaderSplit::focused_beside) {
                    focused == row.id
                } else {
                    list.selection.get() == Some(row.id)
                        || list
                            .detached
                            .with(|open| open.as_ref().is_some_and(|m| m.id == row.id))
                }
            })
        })
    };
    // The keys move through the rows while one has the keyboard, and open
    // each where the reader shows beside the list.
    let focused = signal(None::<MessageId>);
    let focus_target = signal(None::<MessageId>);
    let list_focused = signal(false);
    let viewable = stored(None::<(usize, usize)>);
    // The row the keyboard went to when its own left, and the key that
    // would have led there: that key opens it rather than pass it by.
    let carried = stored(None::<(MessageId, &'static str)>);
    // The row the keys go on from, among `rows`.
    let current = move |rows: &[Rc<MessageSummary>]| {
        let place = |id: Option<MessageId>| rows.iter().position(|row| Some(row.id) == id);
        place(focused.get_untracked()).or_else(|| place(list.selection.get_untracked()))
    };
    // Gives the keyboard to message `id`, the row at `to`, in view.
    let go_to = move |to: usize, id: MessageId| {
        carried.replace(None);
        focused.set(Some(id));
        focus_target.set(Some(id));
        let in_view = viewable
            .get()
            .is_some_and(|(first, last)| first < to && to < last);
        if !in_view && let Ok(index) = u32::try_from(to) {
            list_ref.scroll_to_index(index, nsh_core::geometry::percentage(0.5), px(0.0), false);
        }
    };
    let step = move |key: &'static str, go: Go| {
        let opens = !compact && !list.batch.active.get_untracked();
        let open = untracked(|| list.open()).map(|message| message.id);
        let page = viewable
            .get()
            .map_or(1, |(first, last)| last.saturating_sub(first).max(1));
        let next = list.visible.with_untracked(|rows| {
            let from = current(rows)?;
            let unopened = rows.get(from).is_some_and(|row| {
                opens && open != Some(row.id) && carried.get() == Some((row.id, key))
            });
            let to = if unopened {
                from
            } else {
                go(from, rows.len(), page)?
            };
            rows.get(to).map(|row| (to, row.id))
        });
        let Some((to, id)) = next else { return };
        go_to(to, id);
        if opens {
            list.open_row(store, nav, id);
            if let Some(split) = split {
                split.focus_main();
            }
        }
    };
    // Shift and an arrow take the selection on from its anchor, a row at a
    // time.
    let extend = move |delta: isize| {
        let next = list.visible.with_untracked(|rows| {
            let from = current(rows)?;
            let to = from.checked_add_signed(delta)?;
            Some((rows.get(from)?.id, to, rows.get(to)?.id))
        });
        let Some((from, to, id)) = next else { return };
        list.batch.extend(list, from, id);
        go_to(to, id);
    };
    if is_desktop() {
        list_ref.on_focus_in(move || {
            list_focused.set(true);
            nav.set_pressed_in_reader(false);
        });
        list_ref.on_focus_out(move || list_focused.set(false));
        effect(move || {
            if list_focused.get() {
                let options = KeyOptions {
                    when: nsh_core::keymap::When::NotEditing,
                    repeat: true,
                    for_focus: true,
                    ..Default::default()
                };
                for (key, go) in MOVES {
                    on_key_with(key, options, move |_| step(key, go));
                }
                on_key_with("shift+down", options, move |_| extend(1));
                on_key_with("shift+up", options, move |_| extend(-1));
            }
        });
    }
    let pane = Owner::current();
    if is_desktop() {
        // A row that leaves with the keyboard, as unread mail does once it
        // is read, hands it to the next row, else to the one before.
        let order = stored(Vec::<MessageId>::new());
        effect(move || {
            let now: Vec<_> = list
                .visible
                .with(|rows| rows.iter().map(|row| row.id).collect());
            let stay: HashSet<_> = now.iter().copied().collect();
            let before = order.replace(now);
            if !list_focused.get_untracked() {
                return;
            }
            let Some(at) = focused
                .get_untracked()
                .filter(|id| !stay.contains(id))
                .and_then(|id| before.iter().position(|row| *row == id))
            else {
                return;
            };
            let (earlier, rest) = before.split_at(at);
            let stays = |id: &&MessageId| stay.contains(*id);
            let next = rest
                .iter()
                .skip(1)
                .find(stays)
                .map(|id| (*id, "down"))
                .or_else(|| earlier.iter().rev().find(stays).map(|id| (*id, "up")));
            let Some((id, key)) = next else { return };
            focused.set(Some(id));
            carried.replace(Some((id, key)));
            // The cells show their new rows only after this change rendered.
            pane.run(|| {
                after_answer(move || {
                    if list
                        .visible
                        .with_untracked(|rows| rows.iter().any(|row| row.id == id))
                    {
                        focus_target.set(Some(id));
                    }
                });
            });
        });
    }
    let prefs = use_preferences();
    let swipe = ui::SwipeState::new();
    effect(move || {
        list.visible
            .with(|rows| swipe.follow(|id| rows.iter().any(|row| row.id == id)));
    });
    let rows = nsh_core::element::list(
        move || list.visible.with(Vec::len),
        move |at| {
            let row = computed(move || list.visible.with(|rows| rows.get(at.index()).cloned()));
            let data = computed(move || {
                row.with(|value| {
                    value
                        .as_deref()
                        .map_or_else(ui::MessageRowData::default, |message| {
                            row_data(store, nav, list, message, compact)
                        })
                })
            });
            let row_id = move || row.with(|row| row.as_ref().map(|message| message.id));
            let handle = element_ref();
            if is_desktop() {
                handle.on_focus_in(move || focused.set(untracked(row_id)));
                effect(move || {
                    if let Some(target) = focus_target.get()
                        && row_id() == Some(target)
                    {
                        handle.focus();
                        focus_target.set(None);
                    }
                });
            }
            let selected = move || selected_at(at.index());
            let separated = move || {
                let index = at.index();
                let next = index.saturating_add(1);
                list.visible.with(|rows| next < rows.len())
                    && !selected_at(index)
                    && !selected_at(next)
            };
            let multi = list.batch.active;
            let opened = if compact {
                ui::compact_message_row(data, selected, separated)
            } else {
                // The desktops drag a row by its avatar onto the reading pane.
                let drag = pointer.map(|pointer| ui::RowDrag {
                    value: Rc::new(move || {
                        split::drag_value(row.with(|row| row.as_ref().map(|message| message.id)))
                    }),
                    grab: Rc::new(move || pointer.grab()),
                });
                ui::message_row(data, selected, separated, drag)
            };
            let opened = opened.flex_1().min_w(px(0.0)).element_ref(&handle);
            let opened = opened.on_press(move |press: &PressEvent| {
                let Some(message) = row.get_untracked() else {
                    return;
                };
                let pressed = list.row_press(message.id, press.clicks);
                if pressed == RowPress::Stray {
                    return;
                }
                if let Some(pointer) = pointer {
                    if pointer.click(message.id, false) {
                        // The keys go on from a picked row too.
                        handle.focus();
                        return;
                    }
                } else if multi.get_untracked() {
                    list.batch.toggle(list, message.id);
                    return;
                }
                // A double click's first click showed the message in the
                // reading pane; its second opens it in its own tab.
                if compact || pressed == RowPress::Double {
                    nav.open_reader(message.id, message_subject(&message));
                } else {
                    list.open_row(store, nav, message.id);
                    if let Some(split) = split {
                        split.focus_main();
                    }
                    if is_desktop() {
                        // A pointer's press leaves the keyboard elsewhere;
                        // the arrow keys go on from this row.
                        handle.focus();
                    }
                }
            });
            let band = computed(move || {
                let index = at.index();
                let section = list.pinned.with(|rows| !rows.is_empty());
                list.visible.with(|rows| {
                    // The pinned section comes first and under one heading.
                    let row = rows.get(index).filter(|row| !(section && row.pinned))?;
                    let bucket = ui::date_group(row.date)?;
                    let previous = index
                        .checked_sub(1)
                        .and_then(|index| rows.get(index))
                        .filter(|row| !(section && row.pinned))
                        .and_then(|row| ui::date_group(row.date));
                    (previous != Some(bucket)).then_some(bucket)
                })
            });
            let content =
                ui::mail_row_selection(opened, data, multi, selected, list.batch.busy, move || {
                    let id = row.with_untracked(|row| row.as_ref().map(|message| message.id));
                    if let Some(id) = id {
                        if let Some(pointer) = pointer {
                            pointer.click(id, true);
                        } else {
                            list.batch.toggle(list, id);
                        }
                    }
                });
            let content = swipes::row(swipe, store, list, prefs, pane, row, content);
            let cell = view()
                .child(when(
                    move || band.get().is_some(),
                    move || {
                        // Midnight and new mail rename a band that stays.
                        ui::date_band(move || tr(band.get().unwrap_or("mail.date.this_week"))())
                    },
                ))
                .child(content);
            // On a picked row the menu is about every picked message.
            let chosen = move || {
                row.with(|row| {
                    row.as_ref()
                        .map_or_else(Vec::new, |message| list.batch.with_row(list, message))
                })
            };
            let targets: crate::pages::message_actions::Targets = Rc::new(move || owned(&chosen()));
            let cell = view().child(
                ui::context_menu(cell)
                    .child(crate::pages::message_actions::menu(
                        store,
                        Rc::clone(&targets),
                    ))
                    .child(batch::row_menu(store, list, prefs, pane, chosen))
                    .child(
                        ui::reader::can_save_files()
                            .then(|| crate::pages::settings::export_item(&targets)),
                    )
                    .child(crate::pages::message_actions::block_item(store, &targets))
                    .child(batch::delete_menu_item(store, list, pane, chosen)),
            );
            match pointer {
                Some(pointer) => pointer.cell(cell, at),
                None => cell,
            }
        },
    )
    .estimated_item_size(if compact {
        px(36.0)
    } else if is_desktop() {
        ui::MessageRowData::DESKTOP_HEIGHT
    } else {
        ui::MessageRowData::envelope_height()
    })
    .refreshing(pulling)
    .on_refresh(on_pull)
    .on_viewable_items_change(move |items: &ViewableItems| {
        viewable.replace(items.viewable);
        show_top.set(items.viewable.is_some_and(|(first, _)| first > 0));
    })
    .keys(move || {
        list.visible
            .with(|rows| rows.iter().map(|row| row.id.get()).collect::<Vec<_>>())
    })
    // Reaching the end of the whole mailbox's rows shows the next ones. A
    // filter that hides most rows keeps to the command after the last row:
    // its few rows always sit at the end, and would walk the whole cache.
    // A fling glides on for several screens while the next page loads; one
    // asked for three screens ahead arrives before the glide meets the end,
    // which would spring it back from rows that are still coming.
    .load_more_threshold(3.0)
    .on_load_more(move || {
        if list.filter.get_untracked() == Filter::All && !list.source.with_untracked(Source::remote)
        {
            list.load_more();
        }
    })
    .footer(list_end(store, list, fetching))
    .flex_1()
    .element_ref(&list_ref);
    let rows = if phone {
        ui::phone::under_compose(rows, list_ref, move || !list.batch.active.get())
    } else {
        ui::phone::under_bars(rows, list_ref)
    };
    let room = ui::phone::foot_room();
    view()
        .relative()
        .flex_1()
        .child(match pointer {
            Some(pointer) => pointer.wrap(rows).into_element(),
            None => rows.into_element(),
        })
        .child(when(show_top, move || {
            // It floats over rows: the material keeps the arrow readable
            // on any row, not only under the pointer.
            ui::floating_mark(ui::reader::toolbar_group(), false)
                .absolute()
                .right(ui::GUTTER)
                .bottom(move || {
                    if phone {
                        // Over the button that writes mail.
                        room() + ui::GUTTER + px(ui::phone::COMPOSE_CLEARANCE)
                    } else {
                        ui::GUTTER
                    }
                })
                .rounded_full()
                .child(
                    ui::header_button(Icon::ArrowUp, "mail.back_to_top", || false)
                        .on_press(move || list_ref.scroll_to_offset(px(0.0), !reduce_motion())),
                )
        }))
}
