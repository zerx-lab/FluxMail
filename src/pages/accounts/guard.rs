//! Asks before a dialog's draft is lost.

use nsh_core::prelude::*;

use crate::{nav::ensure_nav, store::Message, ui};

/// While `dirty` (tracked) holds, the settings stay mounted behind another
/// tab, and what would close them hands its continuation to `ask` first.
pub(in crate::pages) fn hold_settings(
    dirty: impl Fn() -> bool + 'static,
    ask: impl Fn(Box<dyn FnOnce()>) + Clone + 'static,
) {
    let nav = ensure_nav();
    let dirty = computed(dirty);
    effect(move || {
        if dirty.get() {
            nav.guard_settings(ask.clone());
        }
    });
}

/// Stands between a draft and the ways out of it (Escape, Cancel, the
/// dimmed window, a step back).
#[derive(Clone, Copy)]
pub(in crate::pages) struct Guard {
    owner: Owner,
    /// Whether the question is on screen.
    asking: Stored<bool>,
    error: Signal<Option<Message>>,
}

impl Guard {
    /// Reports a question that could not be shown in `error`.
    pub(in crate::pages) fn new(error: Signal<Option<Message>>) -> Self {
        Self {
            owner: Owner::current(),
            asking: stored(false),
            error,
        }
    }

    /// Asks the same question before the settings close around the dialog
    /// while `dirty` (tracked) holds. They stay open while it is `busy`.
    pub(in crate::pages) fn hold(
        self,
        dirty: impl Fn() -> bool + 'static,
        busy: impl Fn() -> bool + Clone + 'static,
    ) {
        hold_settings(dirty, move |leave| {
            if !untracked(&busy) {
                self.ask(leave);
            }
        });
    }

    /// Runs `leave`: at once when nothing would be lost, otherwise when the
    /// person agrees to discard what they changed.
    pub(in crate::pages) fn leave(self, dirty: bool, leave: impl FnOnce() + 'static) {
        if dirty {
            self.ask(leave);
        } else {
            leave();
        }
    }

    fn ask(self, leave: impl FnOnce() + 'static) {
        if self.asking.replace(true) {
            return;
        }
        self.owner.run(|| {
            spawn(async move {
                let answer = ui::confirm_destructive(
                    nsh_core::t!("accounts.tools.discard_title"),
                    "accounts.tools.discard_hint",
                    "rules.discard.action",
                )
                .await;
                self.asking.replace(false);
                match answer {
                    Ok(true) => leave(),
                    Ok(false) => {}
                    Err(message) => self.error.set(Some(message)),
                }
            });
        });
    }
}

/// The text of a refusal on screen; it follows a change of language.
pub(super) fn message_text(
    message: Signal<Option<Message>>,
) -> impl Fn() -> SharedString + Copy + 'static {
    move || {
        SharedString::from(
            message
                .with(|message| message.as_ref().map(Message::text))
                .unwrap_or_default(),
        )
    }
}

/// The refusal under a form, while there is one.
pub(in crate::pages) fn error_line(message: Signal<Option<Message>>) -> impl IntoElement {
    when(
        move || message.with(Option::is_some),
        move || ui::inline_error(message_text(message)),
    )
}
