//! Errors remain queued until acknowledged. One short-lived move receipt
//! survives changes of reader, but is superseded by the next successful move.

use std::{collections::VecDeque, rc::Rc};

use fluxmail_proto::{AccountId, MailboxId, MessageId};
use nsh_core::prelude::*;

use super::Message;

#[derive(PartialEq)]
pub(crate) struct Notice {
    pub(crate) id: u64,
    pub(crate) title: &'static str,
    pub(crate) subject: Option<SharedString>,
    pub(crate) message: Message,
    pub(crate) sync_account: Option<AccountId>,
}

#[derive(PartialEq)]
pub(crate) struct MoveReceipt {
    pub(crate) message: MessageId,
    pub(crate) from: MailboxId,
    pub(crate) to: MailboxId,
    pub(crate) junk_keywords: Option<Vec<String>>,
    pub(crate) description: String,
}

#[derive(Clone, Copy)]
pub(crate) struct Notifications {
    queue: Signal<VecDeque<Rc<Notice>>>,
    sync_deferrals: Signal<usize>,
    movement: Signal<Option<Rc<MoveReceipt>>>,
    next_id: Stored<u64>,
    dialogs: Signal<Vec<u64>>,
    bottom_bars: Signal<Vec<(u64, f32)>>,
}

impl Notifications {
    pub(super) fn new() -> Self {
        Self {
            queue: signal(VecDeque::new()),
            sync_deferrals: signal(0),
            movement: signal(None),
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

    pub(super) fn push(self, title: &'static str, subject: Option<SharedString>, message: Message) {
        self.enqueue(Notice {
            id: self.next_id(),
            title,
            subject,
            message,
            sync_account: None,
        });
    }

    pub(super) fn push_sync(
        self,
        account: AccountId,
        title: &'static str,
        subject: Option<SharedString>,
        message: Message,
    ) {
        self.clear_sync(account);
        self.enqueue(Notice {
            id: self.next_id(),
            title,
            subject,
            message,
            sync_account: Some(account),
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

    /// Keep a draft's actions clear, without delaying errors from saving it.
    pub(crate) fn defer_sync(self) {
        self.sync_deferrals.update(|depth| *depth += 1);
        cleanup(move || {
            if let Some(depth) = self.sync_deferrals.try_get() {
                self.sync_deferrals.try_set(depth - 1);
            }
        });
    }

    pub(crate) fn visible(self, dialog: Option<u64>) -> Option<Rc<Notice>> {
        if self.dialogs.with(|dialogs| dialogs.last().copied()) != dialog {
            return None;
        }
        let defer = self.sync_deferrals.get() > 0;
        self.queue.with(|q| {
            q.iter()
                .find(|n| !defer || n.sync_account.is_none())
                .cloned()
        })
    }

    pub(crate) fn moved(self, receipt: MoveReceipt) {
        self.movement.set(Some(Rc::new(receipt)));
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

    pub(crate) fn forget_move(self, message: MessageId) {
        if self
            .movement
            .with_untracked(|latest| latest.as_ref().is_some_and(|m| m.message == message))
        {
            self.movement.set(None);
        }
    }

    pub(crate) fn dismiss(self, id: u64) {
        self.queue.update(|q| q.retain(|notice| notice.id != id));
    }

    /// NSH draws native dialogs above their window's overlays. Move the one
    /// visible notification into the top dialog and back when it closes.
    pub(crate) fn enter_dialog(self) -> u64 {
        let id = self.next_id();
        self.dialogs.update(|dialogs| dialogs.push(id));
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
        self.bottom_bars.update(|bars| bars.push((id, 0.0)));
        cleanup(move || {
            if let Some(mut bars) = self.bottom_bars.try_get() {
                bars.retain(|(bar, _)| *bar != id);
                self.bottom_bars.try_set(bars);
            }
        });
        move |height| {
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
