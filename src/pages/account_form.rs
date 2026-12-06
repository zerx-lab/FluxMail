//! The form that adds an account once its way is chosen (`add_account`):
//! the address, the name to send as, and the commit that adds it (or signs
//! in with Google first).

use std::rc::Rc;

use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{AddMethod, Message, Store},
    ui::{self, Icon, Variant},
};

/// The text of a refusal that is on screen: read in a closure, it follows a
/// change of language.
fn shown(message: Signal<Option<Message>>) -> impl Fn() -> SharedString + 'static {
    move || {
        SharedString::from(
            message
                .with(|message| message.as_ref().map(Message::text))
                .unwrap_or_default(),
        )
    }
}

/// The form owns its draft and error. Only a successful add of the current
/// draft clears the fields and runs `on_added`; `on_back` returns to the
/// choice of how to add it.
pub(crate) fn account_form(
    store: Store,
    method: AddMethod,
    on_back: impl Fn() + 'static,
    on_added: Rc<dyn Fn()>,
) -> impl IntoElement {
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
    let submit: Rc<dyn Fn()> = Rc::new(move || {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        let (display_name, address_input) = (name.get_untracked(), address.get_untracked());
        let submitted_revision = draft_revision.get();
        let on_added = Rc::clone(&on_added);
        let owner = Owner::current();
        store.run_operation(async move {
            let result = store
                .add_account(&display_name, &address_input, method)
                .await;
            let current = owner.is_live() && draft_revision.get() == submitted_revision;
            batch(|| {
                if owner.is_live() {
                    busy.set(false);
                }
                match result {
                    Ok(()) if current => {
                        name.set(String::new());
                        address.set(String::new());
                        on_added();
                    }
                    Ok(()) => {}
                    Err(
                        message @ (Message::Address(_) | Message::Invalid(_) | Message::Conflict),
                    ) => {
                        if current {
                            error.set(Some(message));
                        }
                    }
                    Err(message) => store.report("notifications.add_account", message),
                }
            });
        });
    });
    let on_submit = |submit: &Rc<dyn Fn()>| {
        let submit = Rc::clone(submit);
        move || submit()
    };
    let commit = match method {
        AddMethod::Automatic => tr("accounts.form.add"),
        AddMethod::Gmail => tr("accounts.form.google"),
    };
    let hint = match method {
        AddMethod::Automatic => tr("accounts.add.other_hint"),
        AddMethod::Gmail => tr("accounts.add.google_hint"),
    };
    view()
        .gap_4()
        .child(ui::note(hint))
        .child(
            ui::text_field("accounts.form.address", address)
                .email()
                .placeholder("accounts.form.address_placeholder")
                .on_edit(edited)
                .on_submit(on_submit(&submit)),
        )
        .child(
            ui::text_field("accounts.form.name", name)
                .optional()
                .placeholder("accounts.form.name_placeholder")
                .on_edit(edited)
                .on_submit(on_submit(&submit)),
        )
        .child(when(
            move || error.with(Option::is_some),
            move || ui::inline_error(shown(error)),
        ))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    ui::icon_label_button(Variant::Ghost, Icon::Back, tr("nav.back"))
                        .disabled(move || busy.get())
                        .on_press(on_back),
                )
                .child(
                    ui::button(Variant::Primary, commit)
                        .busy(move || busy.get())
                        .disabled(move || busy.get())
                        .on_press(on_submit(&submit)),
                ),
        )
}
