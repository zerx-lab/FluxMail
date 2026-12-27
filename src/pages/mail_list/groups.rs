//! The inbox laid out in groups: a few messages of each category, or one
//! group per sender or domain that opens in place.

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use fluxmail_proto::{
    CorrespondenceCursor, Event, MailCategory, MailView, MessageId, MessageScope, MessageSummary,
    ScopeCounts, ScopePageRequest, ScopePick, SenderGroupCursor, SenderGrouping,
};
use nsh_base::theme;
use nsh_core::prelude::*;

use super::{
    MailList, Patch, RowChange, RowPress, Source,
    batch::{self, Action},
    empty_results, list_end, message_subject, retry_strip, row_data, swipes,
};
use crate::{
    i18n::tr,
    nav::{Mailbox, Nav},
    store::{InboxLayout, Load, Message, Preferences, Store, triage::senders_of},
    ui::{self, ButtonSize, Icon, Variant},
};

/// The messages a category shows before "View all".
const SHOWN: usize = 4;
/// The messages of a category kept, to fill the place of those that go.
const SPARE: u32 = 8;
/// The groups one page of senders holds.
const PAGE: u32 = 50;
/// The messages an open group takes at a time.
const ROWS: u32 = 50;
/// The most messages the engine gives at once.
const LARGEST: u32 = 500;
/// How long an answer stands before mail that changed is read again, so that
/// the many events of a sync share one reading.
const GATHER: Duration = Duration::from_secs(1);

const CATEGORIES: [MailCategory; 5] = [
    MailCategory::Primary,
    MailCategory::Updates,
    MailCategory::Promotions,
    MailCategory::Social,
    MailCategory::Forums,
];

/// The layouts to choose from, as the menu and the settings list them.
pub(in crate::pages) const LAYOUTS: [(InboxLayout, &str); 4] = [
    (InboxLayout::List, "triage.layout.list"),
    (InboxLayout::Categories, "triage.layout.categories"),
    (InboxLayout::Senders, "triage.layout.senders"),
    (InboxLayout::Domains, "triage.layout.domains"),
];

/// Where a grouped inbox stands.
#[derive(Clone, Copy)]
pub(super) struct Place {
    pub(super) store: Store,
    pub(super) nav: Nav,
    pub(super) list: MailList,
    pub(super) prefs: Preferences,
    pub(super) pane: Owner,
    pub(super) scope: MessageScope,
    pub(super) layout: InboxLayout,
    pub(super) compact: bool,
    /// Whether older mail is being fetched from the server.
    pub(super) fetching: Signal<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Category(MailCategory),
    /// A sender's address or a domain, as the engine compares them.
    Sender(String),
}

impl Key {
    fn id(&self) -> String {
        match self {
            Self::Category(category) => Mailbox::Category(*category).key(),
            Self::Sender(key) => format!("sender.{key}"),
        }
    }
}

#[derive(Clone, PartialEq)]
struct Head {
    key: Key,
    name: String,
    counts: ScopeCounts,
}

impl Head {
    fn title(&self) -> String {
        match &self.key {
            Key::Category(category) => nsh_core::t!(Mailbox::Category(*category).label()),
            Key::Sender(key) if key.is_empty() => nsh_core::t!("triage.group.no_sender"),
            Key::Sender(_) => self.name.clone(),
        }
    }
}

/// One cell of the list.
#[derive(Clone, PartialEq)]
enum Entry {
    Head(Rc<Head>),
    Message(Rc<MessageSummary>),
    /// "View all" under a category.
    All(MailCategory),
    /// The end of an open group that goes on after the `after` rows it shows.
    More {
        key: String,
        after: usize,
    },
}

impl Entry {
    fn key(&self) -> String {
        match self {
            Self::Head(head) => format!("head.{}", head.key.id()),
            Self::Message(message) => format!("message.{}", message.id.get()),
            Self::All(category) => format!("all.{}", Mailbox::Category(*category).key()),
            Self::More { key, .. } => format!("more.{key}"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Head,
    Message,
    All,
    More,
}

/// A group and the messages read of it so far, newest first.
#[derive(Clone, PartialEq)]
struct Group {
    head: Rc<Head>,
    rows: Vec<Rc<MessageSummary>>,
    /// Where its messages go on.
    next: Option<CorrespondenceCursor>,
}

#[derive(Clone, PartialEq)]
struct Loaded {
    /// The store's revision it was read at.
    revision: u64,
    groups: Vec<Rc<Group>>,
    /// Where the senders go on.
    next: Option<SenderGroupCursor>,
}

impl Loaded {
    /// Reflects a change of the messages shown at once; what it cannot know,
    /// as new mail, comes with the next answer.
    fn apply(&self, place: Place, event: &Event) -> Option<Self> {
        let patch = Patch::of(event)?;
        let mut changed = false;
        let mut groups = Vec::with_capacity(self.groups.len());
        for group in &self.groups {
            match group.apply(place, &patch) {
                None => groups.push(Rc::clone(group)),
                Some(group) => {
                    changed = true;
                    if group.head.counts.total > 0 {
                        groups.push(Rc::new(group));
                    }
                }
            }
        }
        changed.then_some(Self {
            revision: self.revision,
            groups,
            next: self.next,
        })
    }

    fn entries(&self, open: &HashSet<String>) -> Vec<Entry> {
        let mut entries = Vec::new();
        for group in &self.groups {
            entries.push(Entry::Head(Rc::clone(&group.head)));
            match &group.head.key {
                Key::Category(category) => {
                    let shown = group.rows.iter().take(SHOWN);
                    entries.extend(shown.map(|row| Entry::Message(Rc::clone(row))));
                    if usize::try_from(group.head.counts.total).is_ok_and(|total| total > SHOWN) {
                        entries.push(Entry::All(*category));
                    }
                }
                Key::Sender(key) if open.contains(key) => {
                    entries.extend(group.rows.iter().map(|row| Entry::Message(Rc::clone(row))));
                    // A group just opened has nothing read yet.
                    if group.next.is_some() {
                        entries.push(Entry::More {
                            key: key.clone(),
                            after: group.rows.len(),
                        });
                    }
                }
                Key::Sender(_) => {}
            }
        }
        entries
    }
}

impl Group {
    fn apply(&self, place: Place, patch: &Patch<'_>) -> Option<Self> {
        let source = Source::Mailbox(match self.head.key {
            Key::Category(category) => category_scope(category),
            Key::Sender(_) => place.scope,
        });
        let mut counts = self.head.counts;
        let mut changed = false;
        let mut rows = Vec::with_capacity(self.rows.len());
        for row in &self.rows {
            let unread = u32::from(!row.flags.seen);
            match patch.change(place.store, &source, row) {
                RowChange::Keep => rows.push(Rc::clone(row)),
                RowChange::Remove => {
                    changed = true;
                    counts.total = counts.total.saturating_sub(1);
                    counts.unread = counts.unread.saturating_sub(unread);
                }
                RowChange::Update(new) => {
                    changed = true;
                    counts.unread = counts
                        .unread
                        .saturating_sub(unread)
                        .saturating_add(u32::from(!new.flags.seen));
                    rows.push(Rc::new(new.clone()));
                }
            }
        }
        changed.then(|| Self {
            head: Rc::new(Head {
                counts,
                ..(*self.head).clone()
            }),
            rows,
            next: self.next,
        })
    }
}

fn category_scope(category: MailCategory) -> MessageScope {
    MessageScope::View(MailView::Category(category))
}

fn grouping(layout: InboxLayout) -> SenderGrouping {
    if layout == InboxLayout::Domains {
        SenderGrouping::Domain
    } else {
        SenderGrouping::Sender
    }
}

/// The groups on screen and what reads them.
#[derive(Clone, Copy)]
struct Groups {
    place: Place,
    /// Lives as long as the groups show.
    owner: Owner,
    open: Signal<HashSet<String>>,
    /// How many senders to show.
    limit: Signal<u32>,
    /// How many messages to read of the open groups that went on.
    depths: Stored<HashMap<String, u32>>,
    shown: Signal<Option<Rc<Loaded>>>,
    failed: Signal<bool>,
    reading: Signal<bool>,
    /// Something changed since the latest answer was asked for.
    stale: Stored<bool>,
    /// The person waits for what [`Self::stale`] asks for.
    urgent: Stored<bool>,
    /// The latest reading, while it is too recent for mail that changed to
    /// start another.
    resting: Stored<Option<u64>>,
    readings: Stored<u64>,
    /// What happened meanwhile, which the answer may not know.
    missed: Stored<Vec<Event>>,
}

impl Groups {
    fn new(place: Place) -> Self {
        Self {
            place,
            owner: Owner::current(),
            open: signal(HashSet::new()),
            limit: signal(PAGE),
            depths: stored(HashMap::new()),
            shown: signal(None),
            failed: signal(false),
            reading: signal(false),
            stale: stored(false),
            urgent: stored(false),
            resting: stored(None),
            readings: stored(0),
            missed: stored(Vec::new()),
        }
    }

    /// Reads what is missing or out of date. One answer is awaited at a time
    /// and shown even when mail changed meanwhile, so a long sync cannot keep
    /// the groups from ever showing what is new.
    fn refresh(self) {
        self.urgent.replace(true);
        self.start();
    }

    /// [`Self::refresh`] for mail that changed, at most once per [`GATHER`].
    fn catch_up(self) {
        if self.resting.get().is_some() {
            self.stale.replace(true);
        } else {
            self.start();
        }
    }

    fn start(self) {
        if self.reading.get_untracked() {
            self.stale.replace(true);
            return;
        }
        self.reading.set(true);
        let turn = self.readings.with(|readings| {
            *readings = readings.wrapping_add(1);
            *readings
        });
        self.resting.replace(Some(turn));
        self.owner.run(|| {
            spawn(async move {
                loop {
                    self.stale.replace(false);
                    self.urgent.replace(false);
                    self.missed.replace(Vec::new());
                    match self.read().await {
                        Ok(mut loaded) => {
                            for event in self.missed.replace(Vec::new()) {
                                loaded = loaded.apply(self.place, &event).unwrap_or(loaded);
                            }
                            batch(|| {
                                self.failed.set(false);
                                self.shown.set(Some(Rc::new(loaded)));
                            });
                        }
                        Err(error) => {
                            log::warn!("the groups could not be read: {error:?}");
                            self.failed.set(true);
                        }
                    }
                    if !(self.stale.get() && self.urgent.get()) {
                        break;
                    }
                }
                self.reading.set(false);
                timer(GATHER).await;
                // A later reading rests on its own.
                if self.resting.get() == Some(turn) {
                    self.resting.replace(None);
                    if self.stale.get() {
                        self.start();
                    }
                }
            });
        });
    }

    fn follow(self, event: &Event) {
        if self.reading.get_untracked()
            && matches!(
                event,
                Event::AccountRemoved { .. }
                    | Event::MailboxesChanged { .. }
                    | Event::MessagesRemoved { .. }
                    | Event::MessagesUpserted(_)
            )
        {
            self.missed.with(|missed| missed.push(event.clone()));
        }
        let next = self
            .shown
            .with_untracked(|shown| shown.as_ref()?.apply(self.place, event));
        if let Some(next) = next {
            self.shown.set(Some(Rc::new(next)));
        }
    }

    /// Reads the next messages of the group `key`, whose end shows after
    /// `after` rows.
    fn go_on(self, key: String, after: usize) {
        let wanted = u32::try_from(after)
            .unwrap_or(u32::MAX)
            .saturating_add(ROWS);
        self.depths.with(|depths| {
            let depth = depths.entry(key).or_insert(ROWS);
            *depth = wanted.max(*depth);
        });
        self.refresh();
    }

    async fn read(self) -> Result<Loaded, Message> {
        let store = self.place.store;
        let revision = untracked(|| store.mail_revision());
        // What was read at this revision still holds; it only goes on.
        let known = self
            .shown
            .get_untracked()
            .filter(|shown| shown.revision == revision);
        if self.place.layout == InboxLayout::Categories {
            return match known {
                Some(known) => Ok((*known).clone()),
                None => self.categories(revision).await,
            };
        }
        self.senders(revision, known).await
    }

    async fn categories(self, revision: u64) -> Result<Loaded, Message> {
        let mut groups = Vec::new();
        for category in CATEGORIES {
            let page = self
                .place
                .store
                .scope_page(ScopePageRequest {
                    scope: category_scope(category),
                    pick: ScopePick::All,
                    after: None,
                    limit: SPARE,
                    counted: true,
                })
                .await?;
            if page.messages.is_empty() {
                continue;
            }
            groups.push(Rc::new(Group {
                head: Rc::new(Head {
                    key: Key::Category(category),
                    name: String::new(),
                    counts: page.counts.unwrap_or_default(),
                }),
                rows: page.messages.into_iter().map(Rc::new).collect(),
                next: page.next,
            }));
        }
        Ok(Loaded {
            revision,
            groups,
            next: None,
        })
    }

    async fn senders(self, revision: u64, known: Option<Rc<Loaded>>) -> Result<Loaded, Message> {
        let Place {
            store,
            scope,
            layout,
            ..
        } = self.place;
        let by = grouping(layout);
        let limit = self.limit.get_untracked();
        let fresh = known.is_none();
        let mut loaded = known.map_or_else(
            || Loaded {
                revision,
                groups: Vec::new(),
                next: None,
            },
            |known| (*known).clone(),
        );
        let mut more = fresh || loaded.next.is_some();
        while more && u32::try_from(loaded.groups.len()).is_ok_and(|count| count < limit) {
            let page = store.sender_groups(scope, by, loaded.next, PAGE).await?;
            more = u32::try_from(page.len()) == Ok(PAGE);
            loaded.next = if more {
                page.last().map(fluxmail_proto::SenderGroup::cursor)
            } else {
                None
            };
            // New mail can move a group between two pages.
            let listed: HashSet<String> = loaded
                .groups
                .iter()
                .map(|group| group.head.key.id())
                .collect();
            loaded.groups.extend(page.into_iter().filter_map(|group| {
                let key = Key::Sender(group.key);
                (!listed.contains(&key.id())).then(|| {
                    Rc::new(Group {
                        head: Rc::new(Head {
                            key,
                            name: group.name,
                            counts: ScopeCounts {
                                total: group.total,
                                unread: group.unread,
                                highest: Some(group.highest),
                            },
                        }),
                        rows: Vec::new(),
                        next: None,
                    })
                })
            }));
        }
        let open = self.open.get_untracked();
        for group in &mut loaded.groups {
            let Key::Sender(key) = &group.head.key else {
                continue;
            };
            if !open.contains(key) {
                if !group.rows.is_empty() {
                    *group = Rc::new(Group {
                        head: Rc::clone(&group.head),
                        rows: Vec::new(),
                        next: None,
                    });
                }
                continue;
            }
            let wanted = self
                .depths
                .with(|depths| depths.get(key).copied())
                .unwrap_or(ROWS);
            let missing = |rows: &Vec<_>| {
                wanted.saturating_sub(u32::try_from(rows.len()).unwrap_or(u32::MAX))
            };
            if missing(&group.rows) == 0 || (!group.rows.is_empty() && group.next.is_none()) {
                continue;
            }
            let mut request = ScopePageRequest {
                scope,
                pick: ScopePick::Group {
                    by,
                    key: key.clone(),
                },
                after: group.next,
                limit: 0,
                counted: false,
            };
            let mut rows = group.rows.clone();
            loop {
                request.limit = missing(&rows).min(LARGEST);
                if request.limit == 0 {
                    break;
                }
                let page = store.scope_page(request.clone()).await?;
                rows.extend(page.messages.into_iter().map(Rc::new));
                request.after = page.next;
                if request.after.is_none() {
                    break;
                }
            }
            *group = Rc::new(Group {
                head: Rc::clone(&group.head),
                rows,
                next: request.after,
            });
        }
        Ok(loaded)
    }
}

#[derive(Clone, Copy)]
enum Command {
    Read,
    Archive,
    Trash,
    Block,
}

impl Place {
    /// Runs `command` on every message of a group, those not shown too, but
    /// none that came after `head` was counted.
    fn run(self, head: &Head, busy: Signal<bool>, command: Command) {
        let (scope, pick) = match &head.key {
            Key::Category(category) => {
                let scope = category_scope(*category);
                if matches!(command, Command::Read) {
                    crate::pages::mark_all_read(self.store, vec![scope]);
                    return;
                }
                (scope, ScopePick::All)
            }
            Key::Sender(key) => {
                if matches!(command, Command::Block) && self.layout == InboxLayout::Senders {
                    self.store.ask_block(vec![key.clone()]);
                    return;
                }
                let pick = ScopePick::Group {
                    by: grouping(self.layout),
                    key: key.clone(),
                };
                (self.scope, pick)
            }
        };
        busy.set(true);
        let ScopeCounts { total, highest, .. } = head.counts;
        self.store.run_operation(async move {
            let request = ScopePageRequest {
                scope,
                pick,
                after: None,
                limit: 0,
                counted: false,
            };
            let found = async {
                let messages = self.store.whole_scope(request, highest).await?;
                // Older mail can have come back to the group meanwhile.
                let agreed = u32::try_from(messages.len()).is_ok_and(|found| found <= total)
                    || confirm_grown(command, messages.len(), total).await?;
                Ok::<_, Message>(agreed.then_some(messages))
            };
            match found.await {
                Ok(None) => {}
                Ok(Some(messages)) => {
                    let action = match command {
                        Command::Read => Some(Action::Seen(true)),
                        Command::Archive => Some(Action::Archive),
                        Command::Trash => Some(Action::Delete),
                        Command::Block => None,
                    };
                    match action {
                        Some(action) => batch::act(
                            self.store, self.list, self.prefs, self.pane, messages, action,
                        ),
                        None => self.store.ask_block(senders_of(&super::owned(&messages))),
                    }
                }
                Err(error) => self.store.report("notifications.message_action", error),
            }
            busy.try_set(false);
        });
    }

    fn open(self, message: Rc<MessageSummary>) {
        batch(|| {
            self.nav.clear_pending_message();
            if self.compact {
                self.nav.open_reader(message.id, message_subject(&message));
            } else {
                self.list.read_summary(message);
                self.nav.show_message();
            }
        });
    }
}

/// Asks again before `command` moves the `found` messages of a group whose
/// menu named `shown`, fewer.
async fn confirm_grown(command: Command, found: usize, shown: u32) -> Result<bool, Message> {
    let hint = nsh_core::t!("triage.group.grown_hint", shown = shown);
    match command {
        Command::Read | Command::Block => Ok(true),
        Command::Archive => {
            let title = nsh_core::t!("triage.group.grown_archive", count = found);
            ui::confirm_text(title, hint, "mail.reader.archive").await
        }
        Command::Trash => {
            let title = nsh_core::t!("triage.group.grown_trash", count = found);
            ui::confirm_destructive_text(title, hint, "mail.reader.trash").await
        }
    }
}

/// The grouped inbox.
pub(super) fn groups(
    place: Place,
    pulling: Signal<bool>,
    on_pull: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let Place {
        store,
        nav,
        list,
        fetching,
        ..
    } = place;
    let groups = Groups::new(place);
    let Groups {
        open,
        shown,
        failed,
        reading,
        ..
    } = groups;
    let subscription = store.subscribe_events(move |event| groups.follow(event));
    cleanup(move || store.unsubscribe_event(subscription));
    let followed = stored(None);
    effect(move || {
        if !matches!(store.load(), Load::Ready) {
            return;
        }
        let revision = store.mail_revision();
        groups.limit.get();
        open.with(|open| {
            groups
                .depths
                .with(|depths| depths.retain(|key, _| open.contains(key)));
        });
        let known = followed.replace(Some(revision));
        untracked(|| {
            if known.is_some_and(|known| known != revision) {
                groups.catch_up();
            } else {
                groups.refresh();
            }
        });
    });
    let entries = computed(move || {
        shown.with(|shown| {
            shown
                .as_ref()
                .map_or_else(Vec::new, |shown| open.with(|open| shown.entries(open)))
        })
    });
    let busy = signal(false);
    let count = move || entries.with(Vec::len);
    let swipe = ui::SwipeState::new();
    effect(move || {
        let rows: Vec<Rc<MessageSummary>> = entries.with(|entries| {
            entries
                .iter()
                .filter_map(|entry| match entry {
                    Entry::Message(message) => Some(Rc::clone(message)),
                    _ => None,
                })
                .collect()
        });
        swipe.follow(|id| rows.iter().any(|row| row.id == id));
        list.grouped_rows.set(rows);
    });
    cleanup(move || {
        list.grouped_rows.try_set(Vec::new());
    });
    let rows = move || {
        let scroller = element_ref();
        let rows = nsh_core::element::list(count, move |at| {
            let entry = computed(move || entries.with(|entries| entries.get(at.index()).cloned()));
            // A recycled cell keeps its content while the kind is the same.
            let kind = computed(move || {
                entry.with(|entry| {
                    entry.as_ref().map(|entry| match entry {
                        Entry::Head(_) => Kind::Head,
                        Entry::Message(_) => Kind::Message,
                        Entry::All(_) => Kind::All,
                        Entry::More { .. } => Kind::More,
                    })
                })
            });
            view().child(dynamic(move || {
                let kind = kind.get()?;
                Some(untracked(|| match kind {
                    Kind::Head => heading(place, entry, open, busy).into_element(),
                    Kind::Message => message(place, swipe, entry).into_element(),
                    Kind::All => all(nav, entry).into_element(),
                    Kind::More => more(groups, entry).into_element(),
                }))
            }))
        })
        .keys(move || entries.with(|entries| entries.iter().map(Entry::key).collect::<Vec<_>>()))
        .estimated_item_size(px(56.0))
        .refreshing(pulling)
        .on_refresh(on_pull)
        .load_more_threshold(3.0)
        .on_load_more(move || {
            let more = shown
                .with_untracked(|shown| shown.as_ref().is_some_and(|shown| shown.next.is_some()));
            if more && !reading.get_untracked() {
                groups
                    .limit
                    .update(|limit| *limit = limit.saturating_add(PAGE));
            }
        })
        .footer(list_end(store, list, fetching))
        .test_id("grouped-inbox")
        .element_ref(&scroller)
        .flex_1();
        if ui::phone::in_phone_shell() {
            ui::phone::under_compose(rows, scroller, move || !list.batch.active.get())
        } else {
            ui::phone::under_bars(rows, scroller)
        }
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(when(move || count() > 0, rows).otherwise(move || {
            dynamic(move || {
                Some(if failed.get() && !reading.get() {
                    ui::retry_state("mail.list_failed", move || groups.refresh()).into_element()
                } else if shown.with(Option::is_none) {
                    ui::loading_state("mail.loading").into_element()
                } else {
                    untracked(|| {
                        let scroller = element_ref();
                        ui::phone::under_bars(scroll().element_ref(&scroller), scroller)
                            .flex_1()
                            .refreshing(pulling)
                            .on_refresh(on_pull)
                            .child(view().flex_grow(1.0).child(empty_results(store, nav, list)))
                            .child(list_end(store, list, fetching))
                            .into_element()
                    })
                })
            })
        }))
        .child(when(
            move || count() > 0 && failed.get() && !reading.get(),
            move || retry_strip(move || groups.refresh()),
        ))
}

fn heading(
    place: Place,
    entry: Memo<Option<Entry>>,
    open: Signal<HashSet<String>>,
    busy: Signal<bool>,
) -> impl IntoElement {
    let head = computed(move || {
        entry.with(|entry| match entry {
            Some(Entry::Head(head)) => Some(Rc::clone(head)),
            _ => None,
        })
    });
    let title = move || {
        head.with(|head| head.as_ref().map(|head| head.title()))
            .unwrap_or_default()
    };
    let sender = place.layout != InboxLayout::Categories;
    let opened = move || {
        head.with(|head| match head.as_ref().map(|head| &head.key) {
            Some(Key::Sender(key)) => open.with(|open| open.contains(key)),
            _ => false,
        })
    };
    let counts = move || {
        head.with(|head| head.as_ref().map(|head| head.counts))
            .unwrap_or_default()
    };
    let count = move || {
        let ScopeCounts { total, unread, .. } = counts();
        if unread == 0 {
            total.to_string()
        } else {
            nsh_core::t!("triage.group.counts", total = total, unread = unread)
        }
    };
    let count = text(count)
        .text_xs()
        .text_color(move || theme().muted_foreground);
    let run = move |command| {
        if let Some(head) = head.get_untracked() {
            place.run(&head, busy, command);
        }
    };
    let name = view().flex_1().min_w(px(0.0));
    let name = if sender {
        name.child(
            ui::button(Variant::Ghost, title)
                .justify_start()
                .expanded(move || Some(opened()))
                .on_press(move || {
                    let Some(head) = head.get_untracked() else {
                        return;
                    };
                    if let Key::Sender(key) = &head.key {
                        open.update(|open| {
                            if !open.remove(key) {
                                open.insert(key.clone());
                            }
                        });
                    }
                })
                .child(count)
                .child(ui::disclosure_chevron(opened)),
        )
    } else {
        name.flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .child(
                text(title)
                    .role(AccessibilityRole::Header)
                    .flex_shrink(1.0)
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().foreground),
            )
            .child(count)
    };
    let nameless = move || {
        head.with(|head| {
            matches!(head.as_ref().map(|head| &head.key), Some(Key::Sender(key)) if key.is_empty())
        })
    };
    // How many it takes along is said before it is chosen.
    let whole = move |one: &'static str, many: &'static str| {
        move || match counts().total {
            1 => nsh_core::t!(one),
            total => nsh_core::t!(many, count = total),
        }
    };
    let menu = ui::trailing_menu(ui::menu_trigger(ButtonSize::Sm, Icon::More, move || {
        nsh_core::t!("triage.group.actions", name = title())
    }))
    .child(
        ui::menu_item(Some(Icon::MailCheck), tr("triage.group.read"), move || {
            run(Command::Read)
        })
        .disabled(move || busy.get() || counts().unread == 0),
    )
    .child(
        ui::menu_item(
            Some(Icon::Archive),
            whole("triage.group.archive_one", "triage.group.archive"),
            move || run(Command::Archive),
        )
        .disabled(busy),
    )
    .child(sender.then(|| {
        view()
            .child(
                ui::menu_item(Some(Icon::Ban), tr("triage.block"), move || {
                    run(Command::Block)
                })
                .disabled(move || busy.get() || nameless()),
            )
            .child(ui::menu_separator())
            .child(
                ui::danger_menu_item(
                    Some(Icon::Trash),
                    whole("triage.group.trash_one", "triage.group.trash"),
                    move || run(Command::Trash),
                )
                .disabled(busy),
            )
    }));
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .pt_2()
        .pb_1()
        .child(name)
        .child(menu)
}

fn message(
    place: Place,
    swipe: ui::SwipeState<MessageId>,
    entry: Memo<Option<Entry>>,
) -> impl IntoElement {
    let Place {
        store,
        nav,
        list,
        prefs,
        pane,
        compact,
        ..
    } = place;
    let row = computed(move || {
        entry.with(|entry| match entry {
            Some(Entry::Message(message)) => Some(Rc::clone(message)),
            _ => None,
        })
    });
    let data = computed(move || {
        row.with(|row| {
            row.as_deref()
                .map_or_else(ui::MessageRowData::default, |message| {
                    row_data(store, nav, list, message, compact)
                })
        })
    });
    let selected = move || {
        !compact
            && row.with(|row| {
                row.as_ref().is_some_and(|row| {
                    list.selection.get() == Some(row.id)
                        || list
                            .detached
                            .with(|open| open.as_ref().is_some_and(|open| open.id == row.id))
                })
            })
    };
    let opened = if compact {
        ui::compact_message_row(data, selected, || false)
    } else {
        ui::message_row(data, selected, || false, None)
    };
    let opened = opened.on_press(move |press: &PressEvent| {
        let Some(message) = row.get_untracked() else {
            return;
        };
        match list.row_press(message.id, press.clicks) {
            RowPress::Single => place.open(message),
            RowPress::Double => nav.open_reader(message.id, message_subject(&message)),
            RowPress::Stray => {}
        }
    });
    let targets: crate::pages::message_actions::Targets =
        Rc::new(move || row.with(|row| row.iter().map(|message| (**message).clone()).collect()));
    ui::context_menu(swipes::row(swipe, store, list, prefs, pane, row, opened))
        .child(crate::pages::message_actions::menu(
            store,
            Rc::clone(&targets),
        ))
        .child(batch::row_menu(store, list, prefs, pane, move || {
            row.with(|row| row.iter().cloned().collect())
        }))
        .child(crate::pages::message_actions::block_item(store, &targets))
        .child(ui::menu_separator())
        .child(ui::danger_menu_item(
            Some(Icon::Trash),
            tr("mail.reader.trash"),
            move || {
                if let Some(message) = row.get_untracked() {
                    batch::act(store, list, prefs, pane, vec![message], Action::Delete);
                }
            },
        ))
}

fn all(nav: Nav, entry: Memo<Option<Entry>>) -> impl IntoElement {
    let category = move || {
        entry.with(|entry| match entry {
            Some(Entry::All(category)) => Some(Mailbox::Category(*category)),
            _ => None,
        })
    };
    view().px_2().pb_2().flex_row().child(
        ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("triage.group.all"))
            .accessibility_label(move || {
                category().map(|category| {
                    nsh_core::t!("triage.group.all_of", name = nsh_core::t!(category.label()))
                        .into()
                })
            })
            .on_press(move || {
                if let Some(category) = untracked(category) {
                    nav.select_mailbox(category);
                }
            }),
    )
}

/// The end of what an open group shows; coming near the screen, it reads on.
fn more(groups: Groups, entry: Memo<Option<Entry>>) -> impl IntoElement {
    effect(move || {
        if let Some(Entry::More { key, after }) = entry.get() {
            untracked(|| groups.go_on(key, after));
        }
    });
    view()
        .py_3()
        .flex_row()
        .justify_center()
        .child(ui::caption(tr("mail.loading")))
}

/// How the inbox is laid out, chosen over the list.
pub(super) fn layout_menu(list: MailList, prefs: Preferences) -> impl IntoElement {
    when(
        move || list.inbox.get(),
        move || {
            ui::trailing_menu(ui::menu_trigger(
                ButtonSize::Md,
                Icon::Rows,
                tr("triage.layout.title"),
            ))
            .children(layout_items(prefs))
        },
    )
}

/// The inbox's layouts as a group of a phone's list menu.
pub(super) fn layout_section(list: MailList, prefs: Preferences) -> impl IntoElement {
    when(
        move || list.inbox.get(),
        move || {
            view()
                .child(ui::menu_separator())
                .children(layout_items(prefs))
        },
    )
}

fn layout_items(prefs: Preferences) -> [AnyElement; 4] {
    LAYOUTS.map(|(layout, label)| {
        ui::check_menu_item(
            tr(label),
            move || prefs.inbox_layout() == layout,
            move || prefs.set_inbox_layout(layout),
        )
        .into_element()
    })
}
