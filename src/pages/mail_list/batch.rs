mod export;

use std::{
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

use fluxmail_proto::{
    Account, AccountId, Command, Event, FlagChange, Mailbox, MailboxId, MailboxRole, MessageId,
    MessageSummary,
};
use nsh_base::ColumnVisibility;
use nsh_core::{keymap::When, prelude::*};

use super::MailList;
use crate::{
    i18n::tr,
    nav::{Nav, Tab, folder_display_name, folder_sort_rank},
    store::{
        Message, MoveKind, MoveReceipt, Moved, Preferences, Store,
        folders::{ArchiveTarget, archive_target},
        surface_shown,
        triage::Ran,
        use_preferences,
    },
    ui::{self, ButtonSize, Icon, Variant, reader as toolbar},
};

/// Messages to archive once their account's folder is chosen. They are kept
/// here, never as a selection, which stays the person's own.
#[derive(Clone, Copy)]
pub(super) struct Archiving {
    account: Signal<Option<AccountId>>,
    busy: Signal<bool>,
    messages: Stored<Vec<Rc<MessageSummary>>>,
    /// Where they lay when the question was asked.
    asked: Stored<Vec<(MessageId, MailboxId)>>,
}

impl Archiving {
    fn new() -> Self {
        Self {
            account: signal(None),
            busy: signal(false),
            messages: stored(Vec::new()),
            asked: stored(Vec::new()),
        }
    }

    fn ask(self, account: AccountId, messages: Vec<Rc<MessageSummary>>) {
        self.asked.replace(
            messages
                .iter()
                .map(|message| (message.id, message.mailbox))
                .collect(),
        );
        self.messages.replace(messages);
        self.account.set(Some(account));
    }

    /// Lets go of the messages that leave their folder while the question is
    /// open.
    pub(super) fn follow(self, event: &Event) {
        self.messages.with(|messages| {
            if messages.is_empty() {
                return;
            }
            match event {
                Event::MessagesUpserted(rows) => messages.retain_mut(|message| {
                    let Some(row) = rows.iter().find(|row| row.id == message.id) else {
                        return true;
                    };
                    let stays = row.mailbox == message.mailbox;
                    *message = Rc::new(row.clone());
                    stays
                }),
                Event::MessagesRemoved { ids } => {
                    messages.retain(|message| !ids.contains(&message.id));
                }
                Event::AccountRemoved { id } => messages.retain(|message| message.account != *id),
                _ => {}
            }
        });
    }
}

#[derive(Clone, Copy)]
pub(super) struct Selection {
    pub(super) active: Signal<bool>,
    pub(super) busy: Signal<bool>,
    ids: Signal<HashSet<MessageId>>,
    anchor: Stored<Option<MessageId>>,
    explicit: Stored<bool>,
    picker: Signal<Option<bool>>,
    choosing_archive: Signal<Option<AccountId>>,
    pub(super) archiving: Archiving,
}

impl Selection {
    pub(super) fn new() -> Self {
        Self {
            active: signal(false),
            busy: signal(false),
            ids: signal(HashSet::new()),
            anchor: stored(None),
            explicit: stored(false),
            picker: signal(None),
            choosing_archive: signal(None),
            archiving: Archiving::new(),
        }
    }

    pub(super) fn clear(self) {
        batch(|| {
            self.active.set(false);
            self.anchor.replace(None);
            self.explicit.replace(false);
            self.ids.set(HashSet::new());
            self.picker.set(None);
            self.choosing_archive.set(None);
        });
    }

    pub(super) fn contains(self, id: MessageId) -> bool {
        self.ids.with(|ids| ids.contains(&id))
    }

    /// The picked messages the list shows (tracked).
    pub(super) fn messages(self, list: MailList) -> Vec<Rc<MessageSummary>> {
        self.ids.with(|ids| {
            if ids.is_empty() {
                return Vec::new();
            }
            list.visible.with(|rows| {
                rows.iter()
                    .filter(|row| ids.contains(&row.id))
                    .cloned()
                    .collect()
            })
        })
    }

    /// The messages a command on the row of `message` is about: every picked
    /// one when it is among them, else its own (tracked).
    pub(super) fn with_row(
        self,
        list: MailList,
        message: &Rc<MessageSummary>,
    ) -> Vec<Rc<MessageSummary>> {
        if self.active.get() && self.contains(message.id) {
            self.messages(list)
        } else {
            vec![Rc::clone(message)]
        }
    }

    pub(super) fn check_mode(self) -> bool {
        self.explicit.get()
    }

    pub(super) fn base(self, list: MailList, additive: bool) -> HashSet<MessageId> {
        if !additive {
            HashSet::new()
        } else if self.active.get_untracked() {
            self.ids.get_untracked()
        } else if list.auto_selected.get_untracked() {
            HashSet::new()
        } else {
            list.selection.get_untracked().into_iter().collect()
        }
    }

    pub(super) fn select(self, ids: HashSet<MessageId>, anchor: Option<MessageId>) {
        batch(|| {
            if ids.is_empty() && !self.check_mode() {
                self.clear();
            } else {
                self.anchor.replace(anchor);
                self.ids.set(ids);
                self.active.set(true);
            }
        });
    }

    pub(super) fn toggle(self, list: MailList, id: MessageId) {
        if self.busy.get_untracked() {
            return;
        }
        if !self.active.get_untracked() {
            let mut ids = self.base(list, true);
            if !ids.remove(&id) {
                ids.insert(id);
            }
            self.select(ids, Some(id));
            return;
        }
        self.anchor.replace(Some(id));
        self.ids.update(|ids| {
            if !ids.remove(&id) {
                ids.insert(id);
            }
        });
        if !self.check_mode() && self.ids.with_untracked(HashSet::is_empty) {
            self.clear();
        }
    }

    pub(super) fn range(self, list: MailList, id: MessageId, additive: bool) {
        let anchor = self.anchor.get().or_else(|| list.selection.get_untracked());
        list.visible.with_untracked(|rows| {
            let Some(end) = rows.iter().position(|row| row.id == id) else {
                return;
            };
            let start = rows
                .iter()
                .position(|row| Some(row.id) == anchor)
                .unwrap_or(end);
            let mut ids = self.base(list, additive);
            if let Some(range) = rows.get(start.min(end)..=start.max(end)) {
                ids.extend(range.iter().map(|row| row.id));
            }
            self.select(ids, rows.get(start).map(|row| row.id));
        });
    }

    /// Takes the selection on to `to`, as Shift and an arrow do; without a
    /// listed anchor it starts from `from`, the row the keyboard was on.
    pub(super) fn extend(self, list: MailList, from: MessageId, to: MessageId) {
        if self.busy.get_untracked() {
            return;
        }
        let anchored = self.anchor.get().is_some_and(|anchor| {
            list.visible
                .with_untracked(|rows| rows.iter().any(|row| row.id == anchor))
        });
        if !anchored {
            self.anchor.replace(Some(from));
        }
        self.range(list, to, false);
    }

    /// Picks every listed message, keeping the anchor a range starts from.
    fn choose_all(self, list: MailList) {
        let anchor = self.anchor.get().or_else(|| list.selection.get_untracked());
        let ids = list
            .visible
            .with_untracked(|rows| rows.iter().map(|row| row.id).collect());
        self.select(ids, anchor);
    }
}

impl ui::BandRows for MailList {
    type Id = MessageId;

    fn id_at(self, index: usize) -> Option<MessageId> {
        self.visible
            .with_untracked(|rows| rows.get(index).map(|row| row.id))
    }

    fn busy(self) -> bool {
        self.batch.busy.get_untracked()
    }

    fn base(self, additive: bool) -> HashSet<MessageId> {
        self.batch.base(self, additive)
    }

    fn select(self, ids: HashSet<MessageId>, anchor: Option<MessageId>) {
        self.batch.select(ids, anchor);
    }
}

impl ui::ClickRows for MailList {
    fn checking(self) -> bool {
        self.batch.check_mode()
    }

    fn active(self) -> bool {
        self.batch.active.get_untracked()
    }

    fn toggle(self, id: MessageId) {
        self.batch.toggle(self, id);
    }

    fn range(self, id: MessageId, additive: bool) {
        self.batch.range(self, id, additive);
    }

    fn clear(self) {
        self.batch.clear();
    }
}

/// The most messages one command names.
const CHUNK: usize = 500;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Seen(bool),
    Star(bool),
    Move(MailboxId),
    Copy(MailboxId),
    Archive,
    Delete,
    Junk(bool),
}

#[derive(Default, PartialEq)]
struct Plan {
    commands: Vec<Command>,
    permanent: usize,
}

#[derive(Clone, Default, PartialEq)]
struct Actions {
    messages: Vec<Rc<MessageSummary>>,
    mailboxes: Vec<Mailbox>,
    accounts: Vec<Account>,
    archives: BTreeMap<MailboxId, ArchiveTarget>,
}

impl Actions {
    fn plan(&self, action: Action) -> Option<Plan> {
        if self.messages.is_empty() {
            return None;
        }
        let has_flags = || {
            self.messages.iter().all(|message| {
                self.source(message)
                    .is_some_and(|folder| folder.rights.is_none_or(|rights| rights.write))
            })
        };
        let configured = || {
            self.messages
                .iter()
                .all(|message| self.configured(message.account))
        };
        match action {
            Action::Seen(seen)
                if self.messages.iter().any(|m| m.flags.seen != seen) && has_flags() =>
            {
                Some(self.by_account(|messages| Command::SetFlags {
                    messages,
                    change: FlagChange {
                        seen: Some(seen),
                        ..FlagChange::default()
                    },
                }))
            }
            Action::Star(flagged)
                if self.messages.iter().any(|m| m.flags.flagged != flagged) && has_flags() =>
            {
                Some(self.by_account(|messages| Command::SetFlags {
                    messages,
                    change: FlagChange {
                        flagged: Some(flagged),
                        ..FlagChange::default()
                    },
                }))
            }
            Action::Move(to) | Action::Copy(to) if configured() => {
                let moving = matches!(action, Action::Move(_));
                let target = self.mailboxes.iter().find(|target| target.id == to)?;
                (self.configured(target.account) && self.can_file(target, moving)).then(|| {
                    self.by_account(|messages| {
                        if moving {
                            Command::MoveMessages { messages, to }
                        } else {
                            Command::CopyMessages { messages, to }
                        }
                    })
                })
            }
            Action::Archive if configured() => self.archive(),
            Action::Delete if configured() => self.delete(),
            Action::Junk(junk) if configured() && self.can_mark_junk(junk) => {
                Some(self.by_account(|messages| Command::MarkJunk { messages, junk }))
            }
            _ => None,
        }
    }

    /// One command per account: when one fails, the others still run, and
    /// what they moved is known and can be undone.
    fn by_account(&self, command: impl Fn(Vec<MessageId>) -> Command) -> Plan {
        let mut accounts = BTreeMap::<AccountId, Vec<MessageId>>::new();
        for message in &self.messages {
            accounts
                .entry(message.account)
                .or_default()
                .push(message.id);
        }
        Plan {
            commands: accounts.into_values().map(command).collect(),
            permanent: 0,
        }
    }

    fn source(&self, message: &MessageSummary) -> Option<&Mailbox> {
        self.mailboxes
            .iter()
            .find(|folder| folder.id == message.mailbox && folder.selectable)
    }

    fn role(&self, account: AccountId, role: MailboxRole) -> Option<&Mailbox> {
        self.mailboxes
            .iter()
            .find(|folder| folder.account == account && folder.role == role && folder.selectable)
    }

    fn can_file(&self, target: &Mailbox, moving: bool) -> bool {
        can_insert(target)
            && self.messages.iter().all(|message| {
                self.source(message).is_some_and(|source| {
                    source.id != target.id
                        && source
                            .rights
                            .is_none_or(|rights| rights.read && (!moving || rights.delete))
                })
            })
    }

    fn configured(&self, id: AccountId) -> bool {
        self.accounts
            .iter()
            .any(|account| account.id == id && account.settings.is_some())
    }

    fn targets(&self, moving: bool) -> impl Iterator<Item = &Mailbox> {
        let configured = !self.messages.is_empty()
            && self
                .messages
                .iter()
                .all(|message| self.configured(message.account));
        self.mailboxes.iter().filter(move |folder| {
            configured && self.configured(folder.account) && self.can_file(folder, moving)
        })
    }

    fn archive_setup(&self) -> Option<AccountId> {
        let account = self.messages.first()?.account;
        self.archives
            .values()
            .all(|target| *target == ArchiveTarget::Choose(account))
            .then_some(account)
    }

    /// An account whose archive folder must be chosen first.
    fn unchosen_archive(&self) -> Option<AccountId> {
        self.archives.values().find_map(|target| match target {
            ArchiveTarget::Choose(account) => Some(*account),
            _ => None,
        })
    }

    fn archive(&self) -> Option<Plan> {
        let mut moves = BTreeMap::<MailboxId, Vec<MessageId>>::new();
        for message in &self.messages {
            match *self.archives.get(&message.mailbox)? {
                ArchiveTarget::Move(to) => moves.entry(to).or_default().push(message.id),
                ArchiveTarget::Already => continue,
                _ => return None,
            }
        }
        (!moves.is_empty()).then(|| Plan {
            commands: move_commands(moves),
            permanent: 0,
        })
    }

    fn delete(&self) -> Option<Plan> {
        let mut moves = BTreeMap::<MailboxId, Vec<MessageId>>::new();
        let mut erase = Vec::new();
        for message in &self.messages {
            let from = self.source(message)?;
            if from.role == MailboxRole::Trash {
                if !from.rights.is_none_or(|rights| rights.delete) {
                    return None;
                }
                erase.push(message.id);
            } else {
                let to = self.role(message.account, MailboxRole::Trash)?;
                move_message(&mut moves, from, to, message.id)?;
            }
        }
        let permanent = erase.len();
        let mut commands = move_commands(moves);
        if permanent > 0 {
            commands.push(Command::DeleteMessages {
                messages: erase,
                permanently: true,
            });
        }
        Some(Plan {
            commands,
            permanent,
        })
    }

    /// What to say once `plan` copied messages, which changes nothing the
    /// list shows.
    fn copied(&self, action: Action, plan: &Plan) -> Option<String> {
        let Action::Copy(to) = action else {
            return None;
        };
        let folder = self.mailboxes.iter().find(|folder| folder.id == to)?;
        let count: usize = plan
            .commands
            .iter()
            .map(|command| match command {
                Command::CopyMessages { messages, .. } => messages.len(),
                _ => 0,
            })
            .sum();
        let key = if count == 1 {
            "mail.batch.copied_one"
        } else {
            "mail.batch.copied"
        };
        Some(nsh_core::t!(
            key,
            count = count,
            folder = folder_display_name(folder)
        ))
    }

    /// What Undo takes back of `plan`; none when a message leaves its
    /// account, where it becomes another one.
    fn receipt(&self, action: Action, plan: &Plan) -> Option<MoveReceipt> {
        let mut moves = Vec::new();
        for command in &plan.commands {
            let (ids, target, marks_junk) = match command {
                Command::MoveMessages { messages, to } => (messages, Some(*to), false),
                Command::MarkJunk { messages, .. } => (messages, None, true),
                _ => continue,
            };
            for message in self.messages.iter().filter(|m| ids.contains(&m.id)) {
                let to = match (target, action) {
                    (Some(to), _) => self.mailboxes.iter().find(|folder| folder.id == to),
                    (None, Action::Junk(true)) => self.role(message.account, MailboxRole::Junk),
                    (None, _) => self.role(message.account, MailboxRole::Inbox),
                }?;
                if to.account != message.account {
                    return None;
                }
                moves.push(Moved::new(message, to.id, marks_junk));
            }
        }
        let kind = match action {
            _ if moves.is_empty() => return None,
            Action::Archive => MoveKind::Archived,
            Action::Delete => MoveKind::Trash,
            Action::Junk(true) => MoveKind::Spam,
            Action::Junk(false) => MoveKind::Restored,
            Action::Move(to) => {
                MoveKind::into(self.mailboxes.iter().find(|folder| folder.id == to)?)
            }
            Action::Seen(_) | Action::Star(_) | Action::Copy(_) => return None,
        };
        Some(MoveReceipt { moves, kind })
    }

    fn can_mark_junk(&self, junk: bool) -> bool {
        let role = if junk {
            MailboxRole::Junk
        } else {
            MailboxRole::Inbox
        };
        self.messages.iter().all(|message| {
            let Some(from) = self.source(message) else {
                return false;
            };
            let Some(to) = self.role(message.account, role) else {
                return false;
            };
            (junk || from.role == MailboxRole::Junk)
                && from.rights.is_none_or(|rights| {
                    rights.write && (from.id == to.id || (rights.read && rights.delete))
                })
                && (from.id == to.id || can_insert(to))
        })
    }
}

fn can_insert(folder: &Mailbox) -> bool {
    folder.selectable && folder.rights.is_none_or(|rights| rights.insert)
}

fn move_message(
    moves: &mut BTreeMap<MailboxId, Vec<MessageId>>,
    from: &Mailbox,
    to: &Mailbox,
    id: MessageId,
) -> Option<()> {
    if !can_insert(to)
        || !from
            .rights
            .is_none_or(|rights| rights.read && rights.delete)
    {
        return None;
    }
    moves.entry(to.id).or_default().push(id);
    Some(())
}

fn move_commands(moves: BTreeMap<MailboxId, Vec<MessageId>>) -> Vec<Command> {
    moves
        .into_iter()
        .map(|(to, messages)| Command::MoveMessages { messages, to })
        .collect()
}

fn selected_actions(store: Store, list: MailList, prefs: Preferences) -> Actions {
    actions_for(store, prefs, list.batch.messages(list))
}

fn actions_for(store: Store, prefs: Preferences, messages: Vec<Rc<MessageSummary>>) -> Actions {
    let (mailboxes, accounts) = if messages.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        (store.mailboxes(), store.accounts())
    };
    let mut archives = BTreeMap::new();
    for message in &messages {
        archives.entry(message.mailbox).or_insert_with(|| {
            mailboxes
                .iter()
                .find(|f| f.id == message.mailbox && f.account == message.account)
                .filter(|_| store.mail_configured(message.account))
                .map_or(ArchiveTarget::Unavailable, |source| {
                    archive_target(&mailboxes, source, prefs.archive_folder(message.account))
                })
        });
    }
    Actions {
        messages,
        mailboxes,
        accounts,
        archives,
    }
}

/// The locale key naming the junk command for `messages`; `None` while
/// neither direction applies (tracked).
pub(super) fn junk_label(
    store: Store,
    prefs: Preferences,
    messages: Vec<Rc<MessageSummary>>,
) -> Option<&'static str> {
    let actions = actions_for(store, prefs, messages);
    // From a junk folder the way out is what is meant.
    if actions.plan(Action::Junk(false)).is_some() {
        Some("mail.reader.not_junk")
    } else {
        actions
            .plan(Action::Junk(true))
            .map(|_| "mail.reader.mark_junk")
    }
}

/// The locale key naming `action` on `messages`; `None` while it does not
/// apply (tracked).
pub(super) fn label(
    store: Store,
    prefs: Preferences,
    messages: &[Rc<MessageSummary>],
    action: Action,
) -> Option<&'static str> {
    let actions = actions_for(store, prefs, messages.to_vec());
    let plan = actions.plan(action);
    match action {
        Action::Archive if actions.archive_setup().is_some() => Some("mail.reader.archive"),
        _ => {
            let plan = plan?;
            Some(match action {
                Action::Seen(true) => "mail.reader.mark_read",
                Action::Seen(false) => "mail.reader.mark_unread",
                Action::Star(true) => "mail.reader.star",
                Action::Star(false) => "mail.reader.unstar",
                Action::Move(_) => "mail.reader.move",
                Action::Copy(_) => "mail.batch.copy",
                Action::Archive => "mail.reader.archive",
                Action::Delete if plan.permanent > 0 => "mail.reader.delete",
                Action::Delete => "mail.reader.trash",
                Action::Junk(true) => "mail.reader.mark_junk",
                Action::Junk(false) => "mail.reader.not_junk",
            })
        }
    }
}

/// Runs `action` on `messages`, any number of them from any folders, with
/// one Undo for all that moved. What one folder or account refuses does not
/// keep the others from it.
pub(super) fn act(
    store: Store,
    list: MailList,
    prefs: Preferences,
    pane: Owner,
    messages: Vec<Rc<MessageSummary>>,
    action: Action,
) {
    act_then(store, list, prefs, pane, messages, action, |_| {});
}

/// [`act`], which then tells `done` whether it went through for all of them.
/// Gives `false`, and never calls `done`, when nothing was sent: something is
/// asked first, or nothing allows it.
pub(super) fn act_then(
    store: Store,
    list: MailList,
    prefs: Preferences,
    pane: Owner,
    messages: Vec<Rc<MessageSummary>>,
    action: Action,
    done: impl FnOnce(bool) + 'static,
) -> bool {
    if let ([message], Action::Delete) = (messages.as_slice(), action)
        && row_deletion(store, list, &[message.id]).is_some_and(|(_, plan)| plan.permanent > 0)
    {
        // From Trash it is for good, and asks first.
        delete_rows(store, list, pane, vec![message.id]);
        return false;
    }
    if matches!(action, Action::Archive) {
        let account = untracked(|| actions_for(store, prefs, messages.clone()).unchosen_archive());
        if let Some(account) = account {
            list.batch.archiving.ask(account, messages);
            return false;
        }
    }
    let total = messages.len();
    let mut folders = BTreeMap::<MailboxId, Vec<Rc<MessageSummary>>>::new();
    for message in messages {
        let done = match action {
            Action::Seen(seen) => message.flags.seen == seen,
            Action::Star(starred) => message.flags.flagged == starred,
            _ => false,
        };
        if !done {
            folders.entry(message.mailbox).or_default().push(message);
        }
    }
    let mut parts = Vec::new();
    let mut all = Ran::default();
    for messages in folders.into_values() {
        for chunk in messages.chunks(CHUNK) {
            let actions = untracked(|| actions_for(store, prefs, chunk.to_vec()));
            match actions.plan(action).filter(|plan| plan.permanent == 0) {
                Some(plan) => {
                    let receipt = actions.receipt(action, &plan);
                    parts.push((plan.commands, receipt));
                }
                None => all.fail(Message::Label("triage.group.refused"), chunk.len()),
            }
        }
    }
    if parts.is_empty() {
        if let Some(failure) = all.failure {
            store.report_unhandled(total, failure);
        }
        return false;
    }
    store.run_operation(async move {
        let mut undo: Option<MoveReceipt> = None;
        for (commands, receipt) in parts {
            let ran = store.run_each(commands).await;
            if let Some(receipt) =
                receipt.and_then(|receipt| receipt.keeping(|id| ran.moved.contains(&id)))
            {
                match &mut undo {
                    Some(undo) => undo.moves.extend(receipt.moves),
                    None => undo = Some(receipt),
                }
            }
            if let Some((error, count)) = ran.failure {
                all.fail(error, count);
            }
        }
        if let Some(receipt) = undo {
            store.notifications().moved(receipt);
        }
        done(all.failure.is_none());
        if let Some(failure) = all.failure {
            store.report_unhandled(total, failure);
        }
    });
    true
}

/// The menu commands that change `messages`, a row's own or all that are
/// picked with it, where they lie or put them away: read, starred, archived,
/// junk.
pub(super) fn row_menu(
    store: Store,
    list: MailList,
    prefs: Preferences,
    pane: Owner,
    messages: impl Fn() -> Vec<Rc<MessageSummary>> + Copy + 'static,
) -> impl IntoElement {
    // The menu places its items only while open: what applies is known then.
    dynamic(move || {
        let messages = untracked(messages);
        if messages.is_empty() {
            return None;
        }
        let picked = untracked(|| {
            list.batch.active.get() && messages.iter().all(|row| list.batch.contains(row.id))
        });
        let junk = untracked(|| junk_label(store, prefs, messages.clone()))
            != Some("mail.reader.not_junk");
        let item = |glyph, action| {
            let messages = messages.clone();
            untracked(|| label(store, prefs, &messages, action)).map(|name| {
                ui::menu_item(Some(glyph), tr(name), move || {
                    // As after a command of the bar, picking ends once it
                    // went through for all of them.
                    let done = move |all| {
                        if all && picked && pane.is_live() {
                            list.batch.clear();
                        }
                    };
                    act_then(store, list, prefs, pane, messages.clone(), action, done);
                })
            })
        };
        let seen = messages.iter().all(|message| message.flags.seen);
        let starred = messages.iter().all(|message| message.flags.flagged);
        Some(
            view()
                .child(ui::menu_separator())
                .child(item(
                    if seen { Icon::Mail } else { Icon::MailCheck },
                    Action::Seen(!seen),
                ))
                .child(item(
                    if starred {
                        Icon::StarFilled
                    } else {
                        Icon::Star
                    },
                    Action::Star(!starred),
                ))
                .child(item(Icon::Archive, Action::Archive))
                .child(item(
                    if junk { Icon::Junk } else { Icon::Inbox },
                    Action::Junk(junk),
                ))
                .into_element(),
        )
    })
}

/// The plan to delete the listed messages `ids` as the delete button deletes
/// a selection, made from their rows as shown now so it follows their
/// folders; `None` once one is not listed.
fn row_deletion(store: Store, list: MailList, ids: &[MessageId]) -> Option<(Actions, Plan)> {
    let messages: Vec<_> = list.visible.with(|rows| {
        rows.iter()
            .filter(|row| ids.contains(&row.id))
            .cloned()
            .collect()
    });
    if messages.len() != ids.len() {
        return None;
    }
    let actions = Actions {
        messages,
        mailboxes: store.mailboxes(),
        accounts: store.accounts(),
        archives: BTreeMap::new(),
    };
    let plan = actions.plan(Action::Delete)?;
    Some((actions, plan))
}

/// Asks before `plan` deletes messages for good.
async fn confirm_deletion(plan: &Plan) -> Result<bool, Message> {
    let trashed: usize = plan
        .commands
        .iter()
        .map(|command| match command {
            Command::MoveMessages { messages, .. } => messages.len(),
            _ => 0,
        })
        .sum();
    let (title, consequence) = if trashed > 0 {
        (
            nsh_core::t!(
                "mail.batch.delete_mixed_title",
                count = plan.permanent,
                total = plan.permanent.saturating_add(trashed)
            ),
            "mail.batch.delete_mixed_consequence",
        )
    } else if plan.permanent == 1 {
        (
            nsh_core::t!("mail.reader.delete_prompt"),
            "mail.reader.delete_consequence",
        )
    } else {
        (
            nsh_core::t!("mail.batch.delete_title", count = plan.permanent),
            "mail.batch.delete_consequence",
        )
    };
    ui::confirm_destructive(title, consequence, "mail.reader.delete").await
}

/// The row context menu's delete for `messages`: into their accounts' Trash,
/// with one Undo, or, once confirmed, for good from Trash. `pane` is the
/// list's owner, which a confirmed deletion needs alive.
pub(super) fn delete_menu_item(
    store: Store,
    list: MailList,
    pane: Owner,
    messages: impl Fn() -> Vec<Rc<MessageSummary>> + Copy + 'static,
) -> impl IntoElement {
    let ids = move || -> Vec<MessageId> { messages().iter().map(|message| message.id).collect() };
    // The menu places its items only while open: the plan is made then.
    dynamic(move || {
        untracked(|| {
            let name = computed(move || {
                let (actions, plan) = row_deletion(store, list, &ids())?;
                Some(match (plan.permanent, actions.messages.len()) {
                    (0, _) => "mail.reader.trash",
                    (_, 1) => "mail.reader.delete",
                    _ => "mail.batch.delete",
                })
            });
            let item = ui::danger_menu_item(
                Some(Icon::Trash),
                move || nsh_core::t!(name.get().unwrap_or("mail.reader.trash")),
                move || delete_rows(store, list, pane, untracked(ids)),
            )
            .disabled(move || name.get().is_none() || list.batch.busy.get());
            Some(
                view()
                    .child(ui::menu_separator())
                    .child(item)
                    .into_element(),
            )
        })
    })
}

fn delete_rows(store: Store, list: MailList, pane: Owner, ids: Vec<MessageId>) {
    const FAILED: &str = "notifications.message_action";
    let Some((actions, plan)) = untracked(|| row_deletion(store, list, &ids)) else {
        store.report(FAILED, Message::MailOperation);
        return;
    };
    let receipt = actions.receipt(Action::Delete, &plan);
    store.run_operation(async move {
        if plan.permanent > 0 {
            match confirm_deletion(&plan).await {
                Ok(true) if pane.is_live() => {}
                Ok(_) => return,
                Err(error) => {
                    store.report(FAILED, error);
                    return;
                }
            }
            // The messages can leave Trash while the alert is open.
            if untracked(|| row_deletion(store, list, &ids))
                .is_none_or(|(_, current)| current != plan)
            {
                store.report(FAILED, Message::MailOperation);
                return;
            }
        }
        let ran = store.run_each(plan.commands).await;
        for id in ran.deleted {
            store.notifications().forget_move(id);
        }
        if let Some(receipt) =
            receipt.and_then(|receipt| receipt.keeping(|id| ran.moved.contains(&id)))
        {
            store.notifications().moved(receipt);
        }
        if let Some(failure) = ran.failure {
            store.report_unhandled(ids.len(), failure);
        }
    });
}

pub(super) fn select_button(list: MailList) -> impl IntoElement {
    let phone = ui::phone::in_phone_shell();
    let selection = list.batch;
    when(
        move || !selection.active.get() && list.grouped.with(Option::is_none),
        move || {
            let button = if phone {
                ui::phone::bar_button(|| (Icon::CheckCircle, None), tr("mail.batch.select"))
            } else {
                ui::header_button(Icon::CheckCircle, "mail.batch.select", || false)
            };
            button
                .disabled(move || selection.busy.get() || list.visible.with(Vec::is_empty))
                .on_press(move || start_picking(list))
        },
    )
}

pub(super) fn start_picking(list: MailList) {
    list.batch.explicit.replace(true);
    list.batch.active.set(true);
}

/// How many of the listed messages are picked (tracked).
fn picked(list: MailList) -> usize {
    list.visible.with(|rows| {
        rows.iter()
            .filter(|row| list.batch.contains(row.id))
            .count()
    })
}

fn all_picked(list: MailList) -> bool {
    let shown = list.visible.with(Vec::len);
    shown > 0 && picked(list) == shown
}

/// What a phone's bar says while messages are picked (tracked).
pub(super) fn picked_title(list: MailList) -> String {
    if list.batch.busy.get() {
        nsh_core::t!("mail.batch.working")
    } else {
        nsh_core::t!("mail.batch.count", count = picked(list))
    }
}

/// The name of [`pick_all`] (tracked).
pub(super) fn pick_all_label(list: MailList) -> String {
    nsh_core::t!(if all_picked(list) {
        "mail.batch.clear"
    } else {
        "mail.batch.select_all"
    })
}

/// Picks every listed message, or lets them all go once they are picked.
pub(super) fn pick_all(list: MailList) {
    let ids = if untracked(|| all_picked(list)) {
        HashSet::new()
    } else {
        list.visible
            .with_untracked(|rows| rows.iter().map(|row| row.id).collect())
    };
    list.batch.ids.set(ids);
}

/// The bar over a phone's list while messages are picked: the way out, how
/// many there are, and all of them at once. Their commands are at the
/// screen's foot ([`controls`]).
pub(super) fn phone_bar(list: MailList) -> impl IntoElement {
    let selection = list.batch;
    ui::phone::top_bar(
        ui::phone::bar_button(|| (Icon::Close, None), tr("mail.batch.done"))
            .disabled(selection.busy)
            .on_press(move || selection.clear()),
        ui::phone::bar_title(move || picked_title(list), None),
        ui::phone::bar_text_button(move || pick_all_label(list))
            .disabled(move || selection.busy.get() || list.visible.with(Vec::is_empty))
            .on_press(move || pick_all(list)),
    )
}

pub(super) fn controls(store: Store, nav: Nav, list: MailList) -> impl IntoElement {
    let phone = ui::phone::in_phone_shell();
    let selection = list.batch;
    let outcome = Owner::current();
    let prefs = use_preferences();
    let actions = computed(move || selected_actions(store, list, prefs));
    let action_targets: crate::pages::message_actions::Targets = Rc::new(move || {
        actions.with(|actions| {
            actions
                .messages
                .iter()
                .map(|message| (**message).clone())
                .collect()
        })
    });
    let count = computed(move || actions.with(|actions| actions.messages.len()));
    let visible_count = computed(move || list.visible.with(Vec::len));
    // Picking ends when every picked row has left the list, whatever took
    // them: the commands are the open message's again.
    effect(move || {
        if selection.active.get()
            && !selection.busy.get()
            && count.get() == 0
            && !selection.ids.with(HashSet::is_empty)
            && list.with_page(|page| page.is_some())
        {
            selection.clear();
        }
    });
    let picker = selection.picker;
    let set_all = move || {
        if selection.busy.get_untracked() || visible_count.get_untracked() == 0 {
            return;
        }
        if count.get_untracked() == visible_count.get_untracked() {
            selection.ids.set(HashSet::new());
        } else {
            selection.ids.set(
                list.visible
                    .with_untracked(|rows| rows.iter().map(|row| row.id).collect()),
            );
        }
    };
    let start = move |action| {
        if !selection.active.get_untracked() || selection.busy.get_untracked() {
            return;
        }
        let Some((plan, receipt, copied, total)) = actions.with_untracked(|actions| {
            let plan = actions.plan(action)?;
            let receipt = actions.receipt(action, &plan);
            let copied = actions.copied(action, &plan);
            Some((plan, receipt, copied, actions.messages.len()))
        }) else {
            return;
        };
        selection.busy.set(true);
        store.run_operation(async move {
            let result = async {
                if plan.permanent > 0 {
                    let confirmed = confirm_deletion(&plan).await?;
                    if !confirmed || !outcome.is_live() || !selection.active.get_untracked() {
                        return Ok(false);
                    }
                    // Folder or selection may change while the alert is open.
                    if !actions
                        .with_untracked(|current| current.plan(action).as_ref() == Some(&plan))
                    {
                        return Err(Message::MailOperation);
                    }
                }
                // What went through can be undone, also when another command
                // failed.
                let ran = store.run_each(plan.commands).await;
                for id in ran.deleted {
                    store.notifications().forget_move(id);
                }
                if let Some(receipt) =
                    receipt.and_then(|receipt| receipt.keeping(|id| ran.moved.contains(&id)))
                {
                    store.notifications().moved(receipt);
                }
                if let Some(failure) = ran.failure {
                    store.report_unhandled(total, failure);
                    return Ok(false);
                }
                if let Some(copied) = copied {
                    store.notifications().done(copied);
                }
                Ok(true)
            }
            .await;
            if let Err(error) = &result {
                store.report("notifications.message_action", error.clone());
            }
            if outcome.is_live() {
                batch(|| {
                    selection.busy.set(false);
                    if matches!(result, Ok(true)) {
                        selection.clear();
                    }
                });
            }
        });
    };
    let destinations = move |moving| {
        actions.with(|actions| {
            let mut folders: Vec<&Mailbox> = actions.targets(moving).collect();
            folders.sort_unstable_by(|left, right| {
                folder_sort_rank(left)
                    .cmp(&folder_sort_rank(right))
                    .then_with(|| left.path.cmp(&right.path))
                    .then_with(|| left.id.cmp(&right.id))
            });
            folders
                .into_iter()
                .map(|folder| ui::PaletteItem {
                    id: folder.id.get().to_string(),
                    label: folder_display_name(folder),
                    group: actions
                        .accounts
                        .iter()
                        .find(|account| account.id == folder.account)
                        .map_or_else(String::new, |account| account.label().to_owned()),
                    shortcut: None,
                    checked: false,
                })
                .collect::<Vec<_>>()
        })
    };
    let over = crate::pages::provide_over_pages();
    let book = crate::pages::provide_book();
    let hotkey = KeyOptions {
        when: When::NotEditing,
        ..KeyOptions::default()
    };
    // Whether the list's shortcuts are its to take (tracked).
    let can_act = move || {
        nav.active() == Tab::Mail
            && !over.open()
            && nav.standalone_page().is_none()
            && !nav.modal_owns_keyboard()
            && !book.editing()
            && store.notifications().open_dialogs() == 0
            && picker.get().is_none()
            && selection.choosing_archive.get().is_none()
            && selection.archiving.account.get().is_none()
            && !selection.busy.get()
    };
    // Another tab ends what a press in the reader chose.
    effect(move || {
        nav.active();
        nav.set_pressed_in_reader(false);
    });
    // On the desktops Select All works before anything is picked; elsewhere
    // once picking. Bound only while the list can answer: a bound key is
    // taken from whatever is in front.
    let shown = surface_shown();
    effect(move || {
        let from_rest = || {
            is_desktop()
                && list.grouped.with(Option::is_none)
                // A narrow window's reader hides the list.
                && !(ui::is_compact() && nav.columns() == ColumnVisibility::DetailOnly)
        };
        // Text the pointer chose in the reader takes Select All itself.
        if (selection.active.get() || from_rest())
            && !nav.pressed_in_reader()
            && shown()
            && can_act()
        {
            on_key_with("mod+a", hotkey, move |_| {
                if can_act() {
                    selection.choose_all(list);
                }
            });
        }
    });
    let batch_action_targets = Rc::clone(&action_targets);
    // A modal over the selection (for example, the project review) owns
    // Escape. A registered shortcut would swallow it even if it did nothing.
    let keyboard_active =
        move || selection.active.get() && store.notifications().open_dialogs() == 0;
    view()
        .child(when(keyboard_active, move || {
            on_key_with("escape", hotkey, move |_| {
                if can_act() {
                    selection.clear();
                }
            });
            view()
        }))
        .child(when(selection.active, move || {
            let batch_action_targets = Rc::clone(&batch_action_targets);
            let command = move |glyph, label, action| {
                ui::menu_item(Some(glyph), tr(label), move || start(action)).disabled(move || {
                    selection.busy.get() || actions.with(|actions| actions.plan(action).is_none())
                })
            };
            let unavailable = move |action| actions.with(|a| a.plan(action).is_none());
            let no_target = move |moving| actions.with(|a| a.targets(moving).next().is_none());
            let summary = view()
                .flex_row()
                .items_center()
                .gap_1()
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                        nsh_core::t!(if count.get() > 0 && count.get() == visible_count.get() {
                            "mail.batch.clear"
                        } else {
                            "mail.batch.select_all"
                        })
                    })
                    .disabled(move || selection.busy.get() || visible_count.get() == 0)
                    .on_press(set_all),
                )
                .child(
                    ui::caption(move || {
                        if selection.busy.get() {
                            nsh_core::t!("mail.batch.working")
                        } else {
                            nsh_core::t!("mail.batch.count", count = count.get())
                        }
                    })
                    .flex_shrink(1.0),
                );
            let tools = when(
                move || count.get() > 0 && !selection.busy.get(),
                move || {
                    let seen =
                        computed(move || actions.with(|a| a.messages.iter().all(|m| m.flags.seen)));
                    let starred = computed(move || {
                        actions.with(|a| a.messages.iter().all(|m| m.flags.flagged))
                    });
                    let deletion = computed(move || {
                        actions.with(|a| a.plan(Action::Delete).map(|plan| plan.permanent > 0))
                    });
                    // With a mixed selection, keep both directions available.
                    let more_targets = Rc::clone(&batch_action_targets);
                    let more = ui::trailing_menu(ui::menu_trigger(
                        ButtonSize::Sm,
                        Icon::More,
                        tr("mail.batch.actions"),
                    ))
                    .child(crate::pages::message_actions::menu(
                        store,
                        Rc::clone(&more_targets),
                    ))
                    .child(toolbar::can_save_files().then(|| export::menu(store, list, outcome)))
                    .child(ui::menu_separator())
                    .child(when(
                        move || {
                            !seen.get() && actions.with(|a| a.messages.iter().any(|m| m.flags.seen))
                        },
                        move || command(Icon::Mail, "mail.reader.mark_unread", Action::Seen(false)),
                    ))
                    .child(when(
                        move || {
                            !starred.get()
                                && actions.with(|a| a.messages.iter().any(|m| m.flags.flagged))
                        },
                        move || {
                            command(Icon::StarFilled, "mail.reader.unstar", Action::Star(false))
                        },
                    ))
                    .child(
                        ui::menu_item(Some(Icon::Copy), tr("mail.batch.copy"), move || {
                            picker.set(Some(false))
                        })
                        .disabled(move || no_target(false)),
                    )
                    .child(
                        ui::reader::can_save_files()
                            .then(|| crate::pages::settings::export_item(&more_targets)),
                    )
                    .child(when(
                        move || {
                            actions.with(|a| {
                                a.archive_setup().is_some() || a.plan(Action::Archive).is_some()
                            })
                        },
                        move || {
                            ui::menu_item(
                                Some(Icon::Archive),
                                tr("mail.reader.archive"),
                                move || {
                                    if let Some(account) =
                                        actions.with_untracked(Actions::archive_setup)
                                    {
                                        selection.choosing_archive.set(Some(account));
                                    } else {
                                        start(Action::Archive);
                                    }
                                },
                            )
                        },
                    ))
                    .child(command(
                        Icon::Junk,
                        "mail.reader.mark_junk",
                        Action::Junk(true),
                    ))
                    .child(command(
                        Icon::Inbox,
                        "mail.reader.not_junk",
                        Action::Junk(false),
                    ))
                    .child(crate::pages::message_actions::block_item(
                        store,
                        &more_targets,
                    ));
                    view()
                        .flex_row()
                        .when(!phone, |tools| tools.flex_wrap().gap_0p5())
                        .when(phone, |tools| tools.justify_around().px_3())
                        .items_center()
                        .min_w(px(0.0))
                        .flex_shrink(1.0)
                        .child(
                            toolbar::read_button(move || seen.get(), None)
                                .disabled(move || unavailable(Action::Seen(!seen.get())))
                                .on_press(move || start(Action::Seen(!seen.get_untracked()))),
                        )
                        .child(
                            toolbar::star_button(move || starred.get(), None)
                                .disabled(move || unavailable(Action::Star(!starred.get())))
                                .on_press(move || start(Action::Star(!starred.get_untracked()))),
                        )
                        .child(
                            toolbar::toolbar_button(
                                || (Icon::MoveTo, None),
                                tr("mail.reader.move"),
                            )
                            .disabled(move || no_target(true))
                            .on_press(move || picker.set(Some(true))),
                        )
                        .child(
                            toolbar::delete_button(
                                move || {
                                    nsh_core::t!(if deletion.get() == Some(true) {
                                        "mail.batch.delete"
                                    } else {
                                        "mail.reader.trash"
                                    })
                                },
                                None,
                            )
                            .disabled(move || deletion.get().is_none())
                            .on_press(move || start(Action::Delete)),
                        )
                        .child(more)
                },
            );
            if phone {
                let none = move || count.get() == 0 && !selection.busy.get();
                return ui::phone::bottom_bar(
                    crate::pages::pinned_bar(store),
                    view().child(tools).child(when(none, || {
                        view()
                            .items_center()
                            .child(ui::phone::bar_hint(tr("phone.pick_hint")))
                    })),
                );
            }
            view()
                .px_4()
                .pb_2()
                .flex_row()
                .items_start()
                .gap_1()
                .child(
                    view()
                        .flex_1()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap_1()
                        .child(summary)
                        .child(tools),
                )
                .child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("mail.batch.done"))
                        .disabled(selection.busy)
                        .on_press(move || selection.clear()),
                )
        }))
        .child(crate::pages::archive::picker(
            store,
            selection.choosing_archive,
            selection.busy,
            move || actions.with(|a| a.messages.iter().map(|m| (m.id, m.mailbox)).collect()),
            move |to| {
                if actions
                    .with_untracked(|a| a.archives.values().all(|t| *t == ArchiveTarget::Move(to)))
                {
                    start(Action::Archive);
                } else {
                    store.report("notifications.message_action", Message::MailOperation);
                }
            },
        ))
        .child(crate::pages::archive::picker(
            store,
            selection.archiving.account,
            selection.archiving.busy,
            move || selection.archiving.asked.get(),
            move |_| {
                let messages = selection.archiving.messages.replace(Vec::new());
                if messages.is_empty() {
                    store.report("notifications.message_action", Message::MailOperation);
                } else {
                    act(store, list, prefs, outcome, messages, Action::Archive);
                }
            },
        ))
        .child(dynamic(move || {
            picker
                .get()
                .filter(|_| selection.active.get())
                .map(|moving| {
                    let title = if moving {
                        "mail.reader.move_title"
                    } else {
                        "mail.batch.copy_title"
                    };
                    ui::palette(
                        tr(title),
                        tr("mail.reader.find_folder"),
                        tr("mail.reader.no_folders"),
                        move || destinations(moving),
                        move |id| {
                            picker.set(None);
                            if let Ok(id) = id.parse() {
                                let id = MailboxId::new(id);
                                start(if moving {
                                    Action::Move(id)
                                } else {
                                    Action::Copy(id)
                                });
                            }
                        },
                        move || picker.set(None),
                    )
                })
        }))
}
