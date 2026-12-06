//! App-owned notices survive page changes and remain until acknowledged.

use std::{collections::VecDeque, rc::Rc};

use nsh_core::prelude::*;

use super::Message;

#[derive(PartialEq)]
pub(crate) struct Notice {
    pub(crate) id: u64,
    pub(crate) title: &'static str,
    pub(crate) subject: Option<SharedString>,
    pub(crate) message: Message,
}

#[derive(Clone, Copy)]
pub(crate) struct Notifications {
    queue: Stored<VecDeque<Rc<Notice>>>,
    visible: Signal<Option<Rc<Notice>>>,
    next_id: Stored<u64>,
    dialogs: Signal<Vec<u64>>,
}

impl Notifications {
    pub(super) fn new() -> Self {
        Self {
            queue: stored(VecDeque::new()),
            visible: signal(None),
            next_id: stored(0),
            dialogs: signal(Vec::new()),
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
}
