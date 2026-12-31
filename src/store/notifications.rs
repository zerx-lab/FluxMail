//! Errors remain queued until acknowledged, in the order they came, except
//! that the answer to a command goes before the sync failures nobody asked
//! about. What is said of an outbox entry holds only while it is there: a
//! newer failure takes the place of the older, and both go with the entry.
//! One short-lived move receipt survives changes of reader, but is
//! superseded by the next successful move.
//! A finished task says so for a moment over either, the latest one only, as
//! does news of the app itself.

use std::{collections::VecDeque, rc::Rc};

use fluxmail_proto::{
    AccountId, KEYWORD_JUNK, KEYWORD_NOT_JUNK, KEYWORD_PHISHING, Mailbox, MailboxId, MailboxRole,
    MessageId, MessageSummary, OutboxId,
};
use nsh_core::prelude::*;

use super::Message;

/// Whether the surface around a scope shows. One kept mounted behind another
/// tab provides it, so its open dialogs cover nothing meanwhile.
#[derive(Clone, Copy)]
struct SurfaceShown(Memo<bool>);

/// Declares that the current scope's surface shows only while `shown`
/// (tracked).
pub(crate) fn provide_surface_shown(shown: impl Fn() -> bool + 'static) {
    provide_context(SurfaceShown(computed(shown)));
}

/// Whether the surface around the current scope shows (tracked): always,
/// where none said otherwise.
pub(crate) fn surface_shown() -> impl Fn() -> bool + Copy + 'static {
    let surface = use_context::<SurfaceShown>();
    move || surface.is_none_or(|SurfaceShown(shown)| shown.get())
}

/// `revision` (tracked) as the surface around the current scope last showed
/// it: one behind another tab asks for nothing until it is back in front.
pub(crate) fn shown_revision(revision: impl Fn() -> u64 + 'static) -> Memo<u64> {
    let shown = surface_shown();
    let last = stored(untracked(&revision));
    computed(move || {
        if shown() {
            last.replace(revision());
        }
        last.get()
    })
}

#[derive(Clone, PartialEq)]
pub(crate) struct Notice {
    pub(crate) id: u64,
    pub(crate) title: &'static str,
    pub(crate) subject: Option<SharedString>,
    pub(crate) message: Message,
    pub(crate) sync_account: Option<AccountId>,
    pub(crate) task: Option<FollowUpNotice>,
    pub(crate) calendar: Option<CalendarNotice>,
    /// Also identifies invitation notices without an actionable token.
    calendar_account: Option<AccountId>,
    /// A sync the app started by itself failed: answers go before it.
    background_sync: bool,
    /// The outbox entry that failed.
    outbox: Option<OutboxId>,
}

#[derive(Clone, PartialEq)]
pub(crate) struct CalendarNotice {
    pub(crate) token: String,
    pub(crate) end: i64,
}

impl CalendarNotice {
    fn system_id(&self) -> Option<String> {
        // Older reminders without a token shared one system identifier.
        // It could now refer to a different calendar.
        (!self.token.is_empty()).then(|| format!("calendar:{}", self.token))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FollowUpNotice {
    pub(crate) message: MessageId,
    pub(super) at: i64,
    pub(super) source: FollowUpSource,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FollowUpSource {
    Task,
    Reply,
    /// The reply notification was already shown when the task rang.
    /// Keep its system id but let the independent task outlive a reply.
    Both,
}

impl FollowUpNotice {
    pub(super) fn system_id(self) -> String {
        let prefix = match self.source {
            FollowUpSource::Task => "task",
            FollowUpSource::Reply | FollowUpSource::Both => "reply",
        };
        format!("{prefix}:{}:{}", self.message.get(), self.at)
    }

    pub(super) fn labels(self) -> (&'static str, &'static str) {
        if self.source == FollowUpSource::Reply {
            ("organizer.reply.alarm", "organizer.reply.due_now")
        } else {
            ("organizer.task.alarm", "organizer.task.due_now")
        }
    }
}

/// One message moved: where from, where to, and the junk marks it had when
/// the move changed them.
#[derive(Clone, PartialEq)]
pub(crate) struct Moved {
    pub(crate) message: MessageId,
    pub(crate) from: MailboxId,
    pub(crate) to: MailboxId,
    pub(crate) junk_keywords: Option<Vec<String>>,
}

impl Moved {
    pub(crate) fn new(message: &MessageSummary, to: MailboxId, marks_junk: bool) -> Self {
        Self {
            message: message.id,
            from: message.mailbox,
            to,
            junk_keywords: marks_junk.then(|| {
                [KEYWORD_JUNK, KEYWORD_NOT_JUNK, KEYWORD_PHISHING]
                    .into_iter()
                    .filter(|key| message.has_keyword(key))
                    .map(str::to_owned)
                    .collect()
            }),
        }
    }
}

/// What a move did with its messages.
#[derive(Clone, PartialEq)]
pub(crate) enum MoveKind {
    Archived,
    Trash,
    Spam,
    Restored,
    /// Marked as phishing where it was, in Spam.
    Flagged,
    Phishing,
    /// Filed in the folder shown under this name.
    Folder(String),
}

impl MoveKind {
    pub(crate) fn into(folder: &Mailbox) -> Self {
        match folder.role {
            MailboxRole::Trash => Self::Trash,
            MailboxRole::Junk => Self::Spam,
            _ => Self::Folder(crate::nav::folder_display_name(folder)),
        }
    }
}

/// What one command moved, for its Undo.
#[derive(PartialEq)]
pub(crate) struct MoveReceipt {
    pub(crate) moves: Vec<Moved>,
    pub(crate) kind: MoveKind,
}

impl MoveReceipt {
    /// What the notice says, for the messages it still covers.
    pub(crate) fn description(&self) -> String {
        let count = self.moves.len();
        let key = match (&self.kind, count) {
            (MoveKind::Archived, 1) => "mail.move.archived",
            (MoveKind::Archived, _) => "mail.move.archived_many",
            (MoveKind::Trash, 1) => "mail.move.trash",
            (MoveKind::Trash, _) => "mail.move.trash_many",
            (MoveKind::Spam, 1) => "mail.move.spam",
            (MoveKind::Spam, _) => "mail.move.spam_many",
            (MoveKind::Restored, 1) => "mail.move.restored",
            (MoveKind::Restored, _) => "mail.move.restored_many",
            (MoveKind::Flagged, _) => "mail.move.flagged",
            (MoveKind::Phishing, _) => "mail.move.phishing",
            (MoveKind::Folder(_), 1) => "mail.move.moved",
            (MoveKind::Folder(_), _) => "mail.move.moved_many",
        };
        match &self.kind {
            MoveKind::Folder(folder) => nsh_core::t!(key, count = count, folder = folder),
            _ => nsh_core::t!(key, count = count),
        }
    }

    /// The receipt for only the messages `keep` holds for, if any.
    pub(crate) fn keeping(&self, keep: impl Fn(MessageId) -> bool) -> Option<Self> {
        let moves: Vec<_> = self
            .moves
            .iter()
            .filter(|moved| keep(moved.message))
            .cloned()
            .collect();
        (!moves.is_empty()).then(|| Self {
            moves,
            kind: self.kind.clone(),
        })
    }
}

/// A command other than a move that can be taken back, for a moment.
pub(crate) struct UndoOffer {
    pub(crate) text: SharedString,
    pub(crate) undo: Rc<dyn Fn()>,
}

impl PartialEq for UndoOffer {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.undo, &other.undo)
    }
}

/// Something about the app itself, said for a moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct News {
    pub(crate) tone: NewsTone,
    pub(crate) title: SharedString,
    pub(crate) detail: SharedString,
    pub(crate) action: Option<NewsAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewsTone {
    Info,
    Failed,
}

/// What a piece of news offers to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewsAction {
    RestartToUpdate,
    /// Opens the page a version is downloaded from by hand.
    OpenReleases,
}

#[derive(Clone, Copy)]
pub(crate) struct Notifications {
    queue: Signal<VecDeque<Rc<Notice>>>,
    sync_deferrals: Signal<usize>,
    sync_cards: Signal<Vec<AccountId>>,
    outbox_deferrals: Signal<Vec<u64>>,
    movement: Signal<Option<Rc<MoveReceipt>>>,
    offer: Signal<Option<(u64, Rc<UndoOffer>)>>,
    done: Signal<Option<(u64, SharedString)>>,
    news: Signal<Option<(u64, Rc<News>)>>,
    next_id: Stored<u64>,
    dialogs: Signal<Vec<u64>>,
    bottom_bars: Signal<Vec<(u64, f32)>>,
}

impl Notifications {
    pub(super) fn new() -> Self {
        Self {
            queue: signal(VecDeque::new()),
            sync_deferrals: signal(0),
            sync_cards: signal(Vec::new()),
            outbox_deferrals: signal(Vec::new()),
            movement: signal(None),
            offer: signal(None),
            done: signal(None),
            news: signal(None),
            next_id: stored(0),
            dialogs: signal(Vec::new()),
            bottom_bars: signal(Vec::new()),
        }
    }

    fn next_id(self) -> u64 {
        self.next_id.with(|id| {
            *id = id.wrapping_add(1);
            *id
        })
    }

    fn notice(
        self,
        title: &'static str,
        subject: Option<SharedString>,
        message: Message,
    ) -> Notice {
        Notice {
            id: self.next_id(),
            title,
            subject,
            message,
            sync_account: None,
            task: None,
            calendar: None,
            calendar_account: None,
            background_sync: false,
            outbox: None,
        }
    }

    pub(super) fn task(self, item: FollowUpNotice, subject: Option<&str>) {
        let (title, body) = item.labels();
        self.enqueue_answer(Notice {
            task: Some(item),
            ..self.notice(
                title,
                subject.map(|text| text.chars().take(160).collect::<String>().into()),
                Message::Label(body),
            )
        });
    }

    pub(super) fn has_follow_up(self, item: FollowUpNotice) -> bool {
        self.pending_follow_up(item).is_some()
    }

    pub(super) fn pending_follow_up(self, item: FollowUpNotice) -> Option<FollowUpNotice> {
        self.queue.with_untracked(|queue| {
            queue
                .iter()
                .filter_map(|notice| notice.task)
                .find(|pending| pending.message == item.message && pending.at == item.at)
        })
    }

    pub(super) fn keep_task(self, message: MessageId, at: i64) {
        let reply = FollowUpNotice {
            message,
            at,
            source: FollowUpSource::Reply,
        };
        if !self.has_follow_up(reply) {
            return;
        }
        self.queue.update(|queue| {
            if let Some(item) = queue.iter_mut().find(|notice| notice.task == Some(reply)) {
                let both = FollowUpNotice {
                    source: FollowUpSource::Both,
                    ..reply
                };
                let (title, body) = both.labels();
                let notice = Rc::make_mut(item);
                notice.task = Some(both);
                notice.title = title;
                notice.message = Message::Label(body);
            }
        });
    }

    pub(super) fn clear_follow_ups(self, gone: impl Fn(FollowUpNotice) -> bool) {
        let remove = |notice: &Rc<Notice>| notice.task.is_some_and(&gone);
        if self.queue.with_untracked(|queue| queue.iter().any(remove)) {
            let mut withdrawn = Vec::new();
            self.queue.update(|queue| {
                queue.retain(|notice| {
                    if let Some(item) = notice.task.filter(|item| gone(*item)) {
                        withdrawn.push(item);
                        return false;
                    }
                    true
                })
            });
            for item in withdrawn {
                close_notification(item.system_id());
            }
        }
    }

    pub(super) fn dismiss_follow_up(self, message: MessageId, at: i64) {
        self.clear_follow_ups(|item| item.message == message && item.at == at);
    }

    pub(super) fn calendar(
        self,
        account: Option<AccountId>,
        token: Option<String>,
        end: i64,
        subject: SharedString,
        body: &'static str,
    ) -> u64 {
        let notice = Notice {
            calendar_account: account,
            calendar: token.map(|token| CalendarNotice { token, end }),
            ..self.notice(
                "notifications.calendar",
                Some(subject),
                Message::Label(body),
            )
        };
        let id = notice.id;
        if notice.calendar.is_some() {
            self.enqueue_answer(notice);
        } else {
            self.enqueue(notice);
        }
        id
    }

    pub(super) fn calendar_waiting(self, id: u64) -> bool {
        self.queue
            .with_untracked(|q| q.iter().any(|notice| notice.id == id))
    }

    pub(super) fn clear_calendar_account(self, account: AccountId) {
        self.clear_calendar_notices(|notice| notice.calendar_account == Some(account));
    }

    /// Opening a system notification also acknowledges its in-app copy.
    pub(crate) fn dismiss_calendar(self, token: &str) {
        self.clear_calendar_notices(|notice| {
            notice
                .calendar
                .as_ref()
                .is_some_and(|item| item.token == token)
        });
    }

    fn clear_calendar_notices(self, gone: impl Fn(&Notice) -> bool) {
        let mut withdrawn = Vec::new();
        self.queue.update(|queue| {
            queue.retain(|notice| {
                if !gone(notice) {
                    return true;
                }
                if let Some(id) = notice.calendar.as_ref().and_then(CalendarNotice::system_id) {
                    withdrawn.push(id);
                }
                false
            })
        });
        for id in withdrawn {
            close_notification(id);
        }
    }

    /// News from the engine, after everything already waiting.
    pub(super) fn push(self, title: &'static str, subject: Option<SharedString>, message: Message) {
        self.enqueue(self.notice(title, subject, message));
    }

    /// An automatic retry may have succeeded before the error became visible.
    pub(super) fn clear_claim_history_error(self) {
        self.queue.update(|queue| {
            queue.retain(|notice| notice.title != "finance.history.title");
        });
    }

    /// The outbox entry `id` failed. The reason it gave before no longer
    /// holds, and hands over its place.
    pub(super) fn push_outbox(
        self,
        id: OutboxId,
        title: &'static str,
        subject: Option<SharedString>,
        message: Message,
    ) {
        let notice = Rc::new(Notice {
            outbox: Some(id),
            ..self.notice(title, subject, message)
        });
        self.queue.update(
            |q| match q.iter_mut().find(|waiting| waiting.outbox == Some(id)) {
                Some(waiting) => *waiting = notice,
                None => q.push_back(notice),
            },
        );
    }

    /// Drops what is said of the outbox entries that `gone` holds for.
    pub(super) fn clear_outbox(self, gone: impl Fn(OutboxId) -> bool) {
        let clears = |notice: &Rc<Notice>| notice.outbox.is_some_and(&gone);
        if self.queue.with_untracked(|q| q.iter().any(clears)) {
            self.queue.update(|q| q.retain(|notice| !clears(notice)));
        }
    }

    /// What came of something the person did.
    pub(super) fn answer(
        self,
        title: &'static str,
        subject: Option<SharedString>,
        message: Message,
    ) {
        self.enqueue_answer(self.notice(title, subject, message));
    }

    /// A sync of `account` that the app started by itself failed.
    pub(super) fn push_sync(
        self,
        account: AccountId,
        title: &'static str,
        subject: Option<SharedString>,
        message: Message,
    ) {
        self.clear_sync(account);
        self.enqueue(Notice {
            sync_account: Some(account),
            background_sync: true,
            ..self.notice(title, subject, message)
        });
    }

    /// A sync or sign-in of `account` that the person asked for failed.
    pub(super) fn answer_sync(
        self,
        account: AccountId,
        title: &'static str,
        subject: Option<SharedString>,
        message: Message,
    ) {
        self.clear_sync(account);
        self.enqueue_answer(Notice {
            sync_account: Some(account),
            ..self.notice(title, subject, message)
        });
    }

    pub(super) fn clear_sync(self, account: AccountId) {
        if self
            .queue
            .with_untracked(|q| q.iter().any(|n| n.sync_account == Some(account)))
        {
            self.queue
                .update(|q| q.retain(|n| n.sync_account != Some(account)));
        }
    }

    fn enqueue(self, notice: Notice) {
        self.queue.update(|q| q.push_back(Rc::new(notice)));
    }

    fn enqueue_answer(self, notice: Notice) {
        self.queue.update(|q| {
            let at = q
                .iter()
                .position(|waiting| waiting.background_sync)
                .unwrap_or(q.len());
            q.insert(at, Rc::new(notice));
        });
    }

    /// Keep a draft's actions clear, without delaying errors from saving it.
    pub(crate) fn defer_sync(self) {
        self.sync_deferrals.update(|depth| *depth += 1);
        cleanup(move || {
            if let Some(depth) = self.sync_deferrals.try_get() {
                self.sync_deferrals.try_set(depth - 1);
            }
        });
    }

    /// While the account's recovery controls are on screen, show its
    /// background error on that card. Leave it in the queue until dismissed
    /// or resolved. Answers to explicit retries and sign-ins stay on top.
    pub(crate) fn card_sync(self, account: AccountId) -> Memo<Option<Rc<Notice>>> {
        self.sync_cards.update(|cards| cards.push(account));
        cleanup(move || {
            if let Some(mut cards) = self.sync_cards.try_get()
                && let Some(at) = cards.iter().position(|id| *id == account)
            {
                cards.swap_remove(at);
                self.sync_cards.try_set(cards);
            }
        });
        computed(move || {
            self.queue.with(|q| {
                q.iter()
                    .find(|n| n.background_sync && n.sync_account == Some(account))
                    .cloned()
            })
        })
    }

    /// A dialog reviewing the unqueued part of a merge must keep its
    /// controls clear of delivery failures from the queued part. Leave the
    /// notices in their queue, including on a switch to another surface.
    pub(crate) fn defer_outbox(self) {
        let Some(dialog) = self.dialogs.with_untracked(|stack| stack.last().copied()) else {
            return;
        };
        self.outbox_deferrals.update(|list| list.push(dialog));
        cleanup(move || {
            if let Some(mut list) = self.outbox_deferrals.try_get()
                && let Some(at) = list.iter().position(|id| *id == dialog)
            {
                list.remove(at);
                self.outbox_deferrals.try_set(list);
            }
        });
    }

    pub(crate) fn top_dialog(self) -> Option<u64> {
        self.dialogs.with(|dialogs| dialogs.last().copied())
    }

    pub(crate) fn visible(self, dialog: Option<u64>) -> Option<Rc<Notice>> {
        if self.top_dialog() != dialog {
            return None;
        }
        let defer = self.sync_deferrals.get() > 0;
        // The reader can finish loading behind a form. Keep its error
        // queued until the reader's retry button is visible again.
        let defer_reader = defer && dialog.is_some();
        let defer_outbox =
            dialog.is_some_and(|id| self.outbox_deferrals.with(|list| list.contains(&id)));
        self.queue.with(|q| {
            q.iter()
                .find(|n| {
                    (!defer || n.sync_account.is_none())
                        && !(n.background_sync
                            && n.sync_account.is_some_and(|account| {
                                self.sync_cards.with(|cards| cards.contains(&account))
                            }))
                        && (!defer_reader || n.title != "mail.reader.failed")
                        && (!defer_outbox || n.outbox.is_none())
                        && (dialog.is_none() || (n.task.is_none() && n.calendar.is_none()))
                })
                .cloned()
        })
    }

    /// Says that a task whose result shows nowhere else is done.
    pub(crate) fn done(self, text: impl Into<SharedString>) {
        self.done.set(Some((self.next_id(), text.into())));
    }

    /// The finished task the top surface names (tracked).
    pub(crate) fn finished(self, dialog: Option<u64>) -> Option<(u64, SharedString)> {
        (self.top_dialog() == dialog)
            .then(|| self.done.get())
            .flatten()
    }

    /// A timeout must not take a newer task's notice.
    pub(crate) fn dismiss_done(self, id: u64) {
        if self
            .done
            .with_untracked(|done| done.as_ref().is_some_and(|(known, _)| *known == id))
        {
            self.done.set(None);
        }
    }

    /// Says `news` for a moment, in place of older news.
    pub(super) fn tell(self, news: News) {
        self.news.set(Some((self.next_id(), Rc::new(news))));
    }

    /// The news the top surface shows (tracked).
    pub(crate) fn news(self, dialog: Option<u64>) -> Option<(u64, Rc<News>)> {
        (self.top_dialog() == dialog)
            .then(|| self.news.get())
            .flatten()
    }

    /// A timeout must not take newer news.
    pub(crate) fn dismiss_news(self, id: u64) {
        if self
            .news
            .with_untracked(|news| news.as_ref().is_some_and(|(known, _)| *known == id))
        {
            self.news.set(None);
        }
    }

    /// How many dialogs cover the window, the command palette included
    /// (tracked).
    pub(crate) fn open_dialogs(self) -> usize {
        self.dialogs.with(Vec::len)
    }

    /// Undo takes back the latest command only: a move and an offer
    /// replace each other.
    pub(crate) fn moved(self, receipt: MoveReceipt) {
        batch(|| {
            self.offer.set(None);
            self.movement.set(Some(Rc::new(receipt)));
        });
    }

    /// Says what a command did, with an Undo that runs `undo`.
    pub(crate) fn offer_undo(self, text: impl Into<SharedString>, undo: impl Fn() + 'static) {
        // A dialog that offers it as it goes can go with its window.
        if self.offer.try_get().is_none() {
            return;
        }
        let offer = Rc::new(UndoOffer {
            text: text.into(),
            undo: Rc::new(undo),
        });
        batch(|| {
            self.movement.set(None);
            self.offer.set(Some((self.next_id(), offer)));
        });
    }

    /// The offer that stands, for [`Self::consume_offer`].
    pub(crate) fn latest_offer(self) -> Option<u64> {
        self.offer
            .with_untracked(|offer| offer.as_ref().map(|(id, _)| *id))
    }

    /// The offer the main window shows (tracked).
    pub(crate) fn undo_offer(self) -> Option<(u64, Rc<UndoOffer>)> {
        self.dialogs
            .with(Vec::is_empty)
            .then(|| self.offer.get())
            .flatten()
    }

    /// Ends the offer `id`; `false` when a newer command replaced it.
    pub(crate) fn consume_offer(self, id: u64) -> bool {
        let current = self
            .offer
            .with_untracked(|offer| offer.as_ref().is_some_and(|(known, _)| *known == id));
        if current {
            self.offer.set(None);
        }
        current
    }

    pub(crate) fn movement(self) -> Option<Rc<MoveReceipt>> {
        self.dialogs
            .with(Vec::is_empty)
            .then(|| self.movement.get())
            .flatten()
    }

    /// A timeout or second press must not consume a newer command.
    pub(crate) fn consume_move(self, receipt: &Rc<MoveReceipt>) -> bool {
        let current = self.movement.with_untracked(|latest| {
            latest
                .as_ref()
                .is_some_and(|latest| Rc::ptr_eq(latest, receipt))
        });
        if current {
            self.movement.set(None);
        }
        current
    }

    /// `message` is gone for good; Undo goes on for the others.
    pub(crate) fn forget_move(self, message: MessageId) {
        let Some(latest) = self.movement.get_untracked() else {
            return;
        };
        if latest.moves.iter().any(|moved| moved.message == message) {
            self.movement
                .set(latest.keeping(|id| id != message).map(Rc::new));
        }
    }

    pub(crate) fn dismiss(self, id: u64) {
        let mut system_id = None;
        self.queue.update(|q| {
            q.retain(|notice| {
                if notice.id == id {
                    system_id = notice
                        .task
                        .map(FollowUpNotice::system_id)
                        .or_else(|| notice.calendar.as_ref().and_then(CalendarNotice::system_id));
                    return false;
                }
                true
            })
        });
        if let Some(id) = system_id {
            close_notification(id);
        }
    }

    /// NSH draws native dialogs above their window's overlays. Move the one
    /// visible notification into the top dialog and back when it closes, or
    /// while the tab it belongs to is behind another.
    pub(crate) fn enter_dialog(self) -> u64 {
        let id = self.next_id();
        self.dialogs.update(|dialogs| dialogs.push(id));
        if let Some(SurfaceShown(shown)) = use_context::<SurfaceShown>() {
            effect(move || {
                let shows = shown.get();
                let counted = self.dialogs.with_untracked(|dialogs| dialogs.contains(&id));
                if shows != counted {
                    self.dialogs.update(|dialogs| {
                        if shows {
                            dialogs.push(id);
                        } else {
                            dialogs.retain(|open| *open != id);
                        }
                    });
                }
            });
        }
        cleanup(move || {
            if let Some(mut dialogs) = self.dialogs.try_get() {
                dialogs.retain(|open| *open != id);
                self.dialogs.try_set(dialogs);
            }
        });
        id
    }

    /// A notice stays until it is acknowledged, so it must not rest on a
    /// control. A bar pinned to the window's bottom edge (the reader's reply
    /// field) says so here for as long as its scope lives, and reports its
    /// height through the returned function as layout gives it one.
    pub(crate) fn pin_bottom_bar(self) -> impl Fn(f32) + Copy + 'static {
        let id = self.next_id();
        let surface = use_context::<SurfaceShown>();
        self.bottom_bars.update(|bars| bars.push((id, 0.0)));
        cleanup(move || {
            if let Some(mut bars) = self.bottom_bars.try_get() {
                bars.retain(|(bar, _)| *bar != id);
                self.bottom_bars.try_set(bars);
            }
        });
        move |height| {
            let height = if surface.is_none_or(|shown| shown.0.get()) {
                height
            } else {
                0.0
            };
            let moved = self.bottom_bars.with_untracked(|bars| {
                bars.iter()
                    .any(|(bar, known)| *bar == id && (known - height).abs() > f32::EPSILON)
            });
            if moved {
                self.bottom_bars.update(|bars| {
                    if let Some((_, known)) = bars.iter_mut().find(|(bar, _)| *bar == id) {
                        *known = height;
                    }
                });
            }
        }
    }

    /// How much of the window's bottom edge the pinned bars take (tracked):
    /// zero without one.
    pub(crate) fn bottom_bar_height(self) -> f32 {
        self.bottom_bars
            .with(|bars| bars.iter().map(|(_, height)| *height).fold(0.0, f32::max))
    }
}
