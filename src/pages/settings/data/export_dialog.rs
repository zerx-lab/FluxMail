//! Exporting from the mail list: the picked messages, or any others chosen by
//! account, folder, date and more.

use std::rc::Rc;

use fluxmail_proto::{ExportSource, MessageId, MessageSummary};
use nsh_core::prelude::*;

use super::{Picker, form_dialog, mail, status};
use crate::{
    i18n::tr,
    pages::message_actions::Targets,
    store::{Store, use_store},
    ui::{self, Icon, Variant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Picked,
    Range,
}

/// The dialog's state, provided by the app's root as the tag editors' is.
#[derive(Clone, Copy)]
struct ExportDialog {
    /// The messages it was opened with.
    messages: Signal<Option<Rc<Vec<MessageSummary>>>>,
}

impl ExportDialog {
    fn ensure() -> Self {
        use_context::<Self>().unwrap_or_else(|| {
            let state = Self {
                messages: signal(None),
            };
            provide_context(state);
            state
        })
    }
}

/// Shares the dialog's state with the whole window; [`export_dialog`] shows
/// it.
pub(crate) fn provide_export_dialog() {
    ExportDialog::ensure();
}

/// Opens the export of `targets`.
pub(crate) fn export_item(targets: &Targets) -> impl IntoElement + use<> {
    let state = ExportDialog::ensure();
    let targets = Rc::clone(targets);
    let able = Rc::clone(&targets);
    ui::menu_item(Some(Icon::FileArchive), tr("data.export.menu"), move || {
        state.messages.set(Some(Rc::new(untracked(|| targets()))));
    })
    .disabled(move || able().is_empty())
}

pub(crate) fn export_dialog() -> impl IntoElement {
    let store = use_store();
    let state = ExportDialog::ensure();
    dynamic(move || {
        let messages = state.messages.get()?;
        Some(untracked(|| dialog(store, state, &messages).into_element()))
    })
}

fn dialog(store: Store, state: ExportDialog, messages: &[MessageSummary]) -> impl IntoElement {
    let close = move || state.messages.set(None);
    let account = messages
        .first()
        .and_then(|message| store.managed_folder(message.mailbox))
        .map(|folder| folder.account);
    let ids: Vec<MessageId> = messages.iter().map(|message| message.id).collect();
    let count = ids.len();
    let scope = signal(Scope::Picked);
    let (target, account_row, folder_row) = mail::pickers(store, account);
    let source = computed(move || match scope.get() {
        Scope::Picked => Some((
            ExportSource::Messages(ids.clone()),
            nsh_core::t!("data.export.picked_name").into(),
        )),
        Scope::Range => target.get().map(mail::Target::source),
    });
    let picker = Picker::new(store);
    let ranged = move || scope.get() == Scope::Range;
    let form = ui::form()
        .row(
            ui::choice(
                "data.export.scope",
                vec![
                    ui::option(Scope::Picked, "data.export.scope.picked"),
                    ui::option(Scope::Range, "data.export.scope.range"),
                ],
                move || scope.get(),
                move |next| scope.set(next),
            )
            .stacked()
            .row()
            .hint(move || match scope.get() {
                Scope::Picked => nsh_core::t!("data.export.picked_count", count = count),
                Scope::Range => String::new(),
            }),
        )
        .row_when(ranged, account_row)
        .row_when(ranged, folder_row);
    let (form, button) = mail::export_form(store, picker, source, form);
    let body = ui::dialog_body()
        .gap_6()
        .child(status::view(store, status::Place::Dialog))
        .child(form);
    form_dialog(
        "data.export.dialog",
        close,
        body,
        // The failure stays in sight with the button while the body scrolls.
        view().flex_1().gap_2().child(picker.feedback()).child(
            view()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(ui::button(Variant::Outline, tr("common.close")).on_press(close))
                .child(button(Variant::Primary)),
        ),
    )
}
