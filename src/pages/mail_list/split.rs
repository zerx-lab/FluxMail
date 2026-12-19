//! The desktop reading pane split in two: the selected message, and one
//! kept beside it. The person drags a message's row by its avatar onto the
//! pane, the side under the pointer saying where it opens, or keeps the
//! selected message beside with `mod+\`, which closes the side again.

use std::rc::Rc;

use fluxmail_proto::{MessageId, MessageSummary};
use nsh_core::{
    drag::{CanDrop, DragEvent, DragValue},
    prelude::*,
};

use super::{MailWorkspace, ensure_mail_workspace, message_subject};
use crate::{
    i18n::tr,
    nav::{Nav, ensure_nav},
    pages::mail_reader::{mail_reader_surface, standalone_message_reader},
    store::{ColumnLayout, Message, Store, use_store},
    ui::{self, DropSide, PaneSurface},
};

/// What a message's row carries while it drags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DraggedMessage(MessageId);

/// What dragging the row of message `id` carries: nothing a destination
/// takes while the row holds no message.
pub(super) fn drag_value(id: Option<MessageId>) -> DragValue {
    id.map_or_else(DragValue::default, |id| DragValue::new(DraggedMessage(id)))
}

/// The message kept beside the selected one, where a drag over the pane
/// would drop, and whether a split pane shows to keep one in.
#[derive(Clone, Copy)]
pub(crate) struct ReaderSplit {
    beside: Signal<Option<MessageId>>,
    over: Signal<Option<DropSide>>,
    shown: Signal<bool>,
}

impl ReaderSplit {
    pub(super) fn new() -> Self {
        Self {
            beside: signal(None),
            over: signal(None),
            shown: signal(false),
        }
    }

    /// Whether message `id` can open beside the selected one (tracked): a
    /// reading pane that splits shows, and `id` is not already there.
    pub(crate) fn can_keep_beside(self, id: MessageId) -> bool {
        self.shown.get() && self.beside.get() != Some(id)
    }

    /// Keeps message `id` beside the selected one.
    pub(crate) fn keep_beside(self, id: MessageId) {
        self.beside.set(Some(id));
    }

    /// The selected message fills the pane again.
    fn close(self) {
        self.beside.set(None);
    }

    fn hover(self, side: Option<DropSide>) {
        if self.over.get_untracked() != side {
            self.over.set(side);
        }
    }
}

/// The desktop reading pane (`mail.rs`'s detail column): the selected
/// message, the one kept beside it, and the drops that put them there.
pub(crate) fn split_reader_surface(layout: ColumnLayout) -> AnyElement {
    let store = use_store();
    let nav = ensure_nav();
    let ws = ensure_mail_workspace();
    let split = ws.split;
    split.shown.set(true);
    cleanup(move || {
        split.shown.try_set(false);
        split.over.try_set(None);
    });
    let open = move || split.beside.with(Option::is_some);
    let (pane, share) = ui::reader_split(layout, open, mail_reader_surface(), move || {
        dynamic(move || {
            split
                .beside
                .get()
                .map(|id| untracked(|| beside(store, nav, ws, id)))
        })
        .into_element()
    });
    on_key("mod+\\", move |_| {
        if split.beside.get_untracked().is_some() {
            split.close();
        } else if let Some(id) = ws
            .selected
            .with_untracked(|message| message.as_ref().map(|message| message.id))
        {
            split.keep_beside(id);
        }
    });
    // With a side open each side takes its own drops; without, the end
    // half of the pane opens one.
    let boundary = move || if open() { share() } else { 0.5 };
    let side_at = move |event: &DragEvent| {
        let width = event.size.width.0;
        if width > 0.0 && event.position.x.0 >= width * untracked(boundary) {
            DropSide::Beside
        } else {
            DropSide::Selected
        }
    };
    pane.can_drop(CanDrop::new(|value: &DragValue| {
        value.downcast_ref::<DraggedMessage>().is_some()
    }))
    .on_drag_over(move |event: &DragEvent| split.hover(Some(side_at(event))))
    .on_drag_leave(move |_: &DragEvent| split.hover(None))
    .on_drop(move |event: &DragEvent| {
        split.hover(None);
        let Some(&DraggedMessage(id)) = event.value.downcast_ref() else {
            return;
        };
        match side_at(event) {
            DropSide::Beside => split.keep_beside(id),
            DropSide::Selected => ws.list.open_row(store, nav, id),
        }
    })
    .child(ui::drop_overlay(boundary, move || split.over.get()))
    .into_element()
}

/// The side of the pane: message `id`, its summary kept current, under a
/// band naming it with the commands that swap it with the selected one and
/// close the side. The side closes when the message goes or moves away.
fn beside(store: Store, nav: Nav, ws: MailWorkspace, id: MessageId) -> AnyElement {
    let split = ws.split;
    let summary = resource(
        move || Some(store.mail_revision()),
        move |_, _| async move { store.message_summary(id).await.map(Rc::new) },
    );
    let selected = computed(move || summary.with(|loaded| loaded.cloned()));
    effect(move || {
        if summary.with_error(|error| error == Some(&Message::NotFound)) {
            split.close();
        }
    });
    let subject = move || {
        selected.with(|message| {
            message.as_deref().map_or_else(
                || SharedString::from(nsh_core::t!("mail.message")),
                message_subject,
            )
        })
    };
    let swap = move || {
        let Some(message) = selected.get_untracked() else {
            return;
        };
        swap_sides(nav, ws, message);
    };
    let reader = when(
        move || selected.with(Option::is_some),
        move || standalone_message_reader(store, nav, selected, id, move || split.close()),
    )
    .otherwise(|| ui::loading_state("mail.loading"));
    ui::pane(PaneSurface::Reader, tr("mail.message"))
        .untitled()
        .content(
            view()
                .flex_1()
                .min_h(px(0.0))
                .child(ui::beside_header(subject, swap, move || split.close()))
                .child(view().flex_1().min_h(px(0.0)).child(reader)),
        )
}

/// The message beside (`message`) becomes the selected one, and the
/// selected one goes beside; with none selected the side closes.
fn swap_sides(nav: Nav, ws: MailWorkspace, message: Rc<MessageSummary>) {
    let selected = ws
        .selected
        .with_untracked(|selected| selected.as_ref().map(|selected| selected.id));
    batch(|| {
        ws.split.beside.set(selected);
        nav.clear_pending_message();
        ws.list.read_summary(message);
        nav.show_message();
    });
}
