//! Errors remain queued until acknowledged. One short-lived move receipt
//! survives changes of reader, but is superseded by the next successful move.

use std::{collections::VecDeque, rc::Rc};

use fluxmail_proto::{MailboxId, MessageId};
use nsh_core::prelude::*;

use super::Message;

#[derive(PartialEq)]
pub(crate) struct Notice {
    pub(crate) id: u64,
    pub(crate) title: &'static str,
    pub(crate) subject: Option<SharedString>,
    pub(crate) message: Message,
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
    queue: Stored<VecDeque<Rc<Notice>>>,
    visible: Signal<Option<Rc<Notice>>>,
    movement: Signal<Option<Rc<MoveReceipt>>>,
    next_id: Stored<u64>,
    dialogs: Signal<Vec<u64>>,
    bottom_bars: Signal<Vec<(u64, f32)>>,
}

impl Notifications {
    pub(super) fn new() -> Self {
        Self {
            queue: stored(VecDeque::new()),
            visible: signal(None),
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
        let notice = Rc::new(Notice {
            id: self.next_id(),
            title,
            subject,
            message,
        });
        let first = self.queue.with(|queue| {
            queue.push_back(Rc::clone(&notice));
            queue.len() == 1
        });
        if first {
            self.visible.set(Some(notice));
        }
    }

    pub(crate) fn visible(self, dialog: Option<u64>) -> Option<Rc<Notice>> {
        if self.dialogs.with(|dialogs| dialogs.last().copied()) == dialog {
            self.visible.get()
        } else {
            None
        }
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
        let next = self.queue.with(|queue| {
            if queue.front().is_some_and(|notice| notice.id == id) {
                queue.pop_front();
                Some(queue.front().cloned())
            } else {
                None
            }
        });
        if let Some(next) = next {
            self.visible.set(next);
        }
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
