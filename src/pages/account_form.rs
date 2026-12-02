//! The form that adds an account: on the welcome before the first one, and
//! in the settings' accounts tab after.

use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{AddMethod, Message, Store},
    ui::{self, Variant},
};

/// The text of a refusal that is on screen: read in a closure, it follows a
/// change of language.
pub(crate) fn shown(message: Signal<Option<Message>>) -> impl Fn() -> SharedString + 'static {
    move || {
        SharedString::from(
            message
                .with(|message| message.as_ref().map(Message::text))
                .unwrap_or_default(),
        )
    }
}

/// How the form's commit sits under its fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Commit {
    /// At the start, its label's width: a form among other sections.
    Start,
    /// Across the form: the one task of its page.
    Full,
}

/// The form owns its draft and error. Only a successful save of the current
/// draft clears the fields.
pub(crate) fn account_form(store: Store, commit: Commit) -> impl IntoElement {
    let name = signal(String::new());
    let address = signal(String::new());
    let error = signal(None::<Message>);
    let busy = signal(false);
    let draft_revision = stored(0_u64);
    // What the error says is about the input before this edit.
    let edited = move || {
        draft_revision.with(|revision| *revision = revision.wrapping_add(1));
        error.set(None);
    };
    let submit = move |method| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        let (display_name, address_input) = (name.get_untracked(), address.get_untracked());
        let submitted_revision = draft_revision.get();
        spawn(async move {
            let result = store
                .add_account(&display_name, &address_input, method)
                .await;
            batch(|| {
                if draft_revision.get() == submitted_revision {
                    match result {
                        Ok(()) => {
                            name.set(String::new());
                            address.set(String::new());
                        }
                        Err(message) => error.set(Some(message)),
                    }
                }
                busy.set(false);
            });
        });
    };
    let add = ui::button(Variant::Primary, tr("accounts.form.add"))
        .busy(move || busy.get())
        .disabled(move || busy.get())
        .on_press(move || submit(AddMethod::Automatic));
    let google = ui::button(Variant::Ghost, tr("accounts.form.google"))
        .disabled(move || busy.get())
        .on_press(move || submit(AddMethod::Gmail));
    view()
        .gap_4()
        .child(
            ui::text_field("accounts.form.name", name)
                .optional()
                .placeholder("accounts.form.name_placeholder")
                .on_edit(edited)
                .on_submit(move || submit(AddMethod::Automatic)),
        )
        .child(
            ui::text_field("accounts.form.address", address)
                .email()
                .placeholder("accounts.form.address_placeholder")
                .on_edit(edited)
                .on_submit(move || submit(AddMethod::Automatic)),
        )
        .child(when(
            move || error.with(Option::is_some),
            move || ui::inline_error(shown(error)),
        ))
        .child(match commit {
            Commit::Start => add.self_start(),
            Commit::Full => add.self_stretch(),
        })
        .child(match commit {
            Commit::Start => google.self_start(),
            Commit::Full => google.self_stretch(),
        })
}
