//! The settings' data section: backup and restore, export and import of
//! mail, and the folders' cleanup rules.

mod backup;
mod export_dialog;
mod mail;
mod period;
mod records;
mod restore;
mod retention;
mod status;
mod views;

use fluxmail_proto::{Mailbox, MailboxId, TransferDelegate, TransferMailbox};
use nsh_core::prelude::*;

use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    nav::folder_display_name,
    store::{Message, Store, use_store},
    ui::{self, ModalPlacement},
};

pub(crate) use export_dialog::{export_dialog, export_item, provide_export_dialog};
pub(in crate::pages) use mail::folder_transfer;

/// Report the actual selected mailbox, including an implicit JMAP default.
fn portable_mailbox(value: &TransferMailbox) -> String {
    let mut label = value.address.to_string();
    if let Some(delegate) = &value.delegate {
        let target = match delegate {
            TransferDelegate::Jmap(id) => id.clone(),
            TransferDelegate::Graph(mail) => mail.to_string(),
        };
        label.push_str(" · ");
        label.push_str(&target);
    }
    crate::mail_security::clean_invisible_text(&label).replace(char::is_control, " ")
}

/// Standalone hot-swappable data settings surface.
pub(super) fn data_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_DATA, data_settings_view)
}

fn data_settings_view() -> impl IntoElement {
    let store = use_store();
    view()
        .gap_6()
        .child(status::view(store, status::Place::Settings))
        .child(backup::section(store))
        .child(mail::section(store))
        .child(retention::section(store))
        .child(records::section(store))
        .child(views::section(store))
}

/// The system's file dialogs for one group of controls: one at a time, none
/// while a transfer runs, and what went wrong shown beside the controls.
#[derive(Clone, Copy)]
struct Picker {
    store: Store,
    open: Signal<bool>,
    issue: Signal<Option<Message>>,
}

impl Picker {
    fn new(store: Store) -> Self {
        Self {
            store,
            open: signal(false),
            issue: signal(None),
        }
    }

    /// Whether the controls take no press now (tracked).
    fn blocked(self) -> bool {
        self.open.get() || self.store.transferring()
    }

    /// Runs `task`, which asks for a file and starts what it is for. It
    /// belongs to the store: leaving the page loses no choice made in a
    /// dialog that is still open.
    fn run(self, task: impl Future<Output = Result<(), Message>> + 'static) {
        if untracked(|| self.blocked()) {
            return;
        }
        batch(|| {
            self.open.set(true);
            self.issue.set(None);
        });
        self.store.run_operation(async move {
            let result = task.await;
            batch(|| {
                self.open.try_set(false);
                if let Err(message) = result {
                    if self.issue.try_get().is_some() {
                        self.issue.set(Some(message));
                    } else {
                        self.store.report("data.pick_failed", message);
                    }
                }
            });
        });
    }

    /// Whether there is something for [`feedback`](Self::feedback) (tracked).
    fn failed(self) -> bool {
        self.issue.with(Option::is_some)
    }

    fn feedback(self) -> impl IntoElement {
        when(
            move || self.issue.with(Option::is_some),
            move || {
                ui::inline_error(move || {
                    self.issue
                        .with(|issue| issue.as_ref().map(Message::text).unwrap_or_default())
                })
            },
        )
    }
}

/// A form over the window: its header, `body` that scrolls and the footer
/// with its actions.
fn form_dialog(
    title: &'static str,
    close: impl Fn() + Copy + 'static,
    body: impl IntoElement,
    footer: impl IntoElement,
) -> impl IntoElement {
    ui::modal(
        tr(title),
        ui::FORM_DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        close,
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .child(ui::dialog_title(tr(title), close))
            .child(
                scroll()
                    .min_h(px(0.0))
                    .style_when(ui::is_compact, |s| s.flex_1())
                    .style_when(
                        || !ui::is_compact(),
                        |s| s.max_h(move || px((window().height.0 - 180.0).clamp(0.0, 600.0))),
                    )
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(body),
            )
            .child(ui::dialog_footer(footer)),
    )
}

/// A folder's name with its parents', which tells two "Archive" apart.
pub(in crate::pages) fn folder_label(folder: &Mailbox) -> String {
    if folder.path.len() > 1 {
        folder.path.join(" / ")
    } else {
        folder_display_name(folder)
    }
}

/// The folder's name, or that it is gone (tracked).
fn folder_name(store: Store, id: MailboxId) -> String {
    store.managed_folder(id).map_or_else(
        || nsh_core::t!("data.folder_gone"),
        |folder| folder_label(&folder),
    )
}
