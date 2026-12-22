//! Asks before a dialog's draft is lost.

use nsh_core::prelude::*;

use crate::{store::Message, ui};

/// Stands between a draft and the ways out of it (Escape, Cancel, the
/// dimmed window, a step back).
#[derive(Clone, Copy)]
pub(super) struct Guard {
    owner: Owner,
    /// Whether the question is on screen.
    asking: Stored<bool>,
    error: Signal<Option<Message>>,
}

impl Guard {
    /// Reports a question that could not be shown in `error`.
    pub(super) fn new(error: Signal<Option<Message>>) -> Self {
        Self {
            owner: Owner::current(),
            asking: stored(false),
            error,
        }
    }

    /// Runs `leave`: at once when nothing would be lost, otherwise when the
    /// person agrees to discard what they changed.
    pub(super) fn leave(self, dirty: bool, leave: impl Fn() + 'static) {
        if !dirty {
            leave();
            return;
        }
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
pub(super) fn error_line(message: Signal<Option<Message>>) -> impl IntoElement {
    when(
        move || message.with(Option::is_some),
        move || ui::inline_error(message_text(message)),
    )
}
