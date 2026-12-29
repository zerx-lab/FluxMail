//! The contacts page owns the current team filter and its navigation.
use nsh_core::prelude::*;

use super::{Book, Place};
use crate::{
    i18n::tr,
    pages::team_picker,
    store::Store,
    ui::{self, ButtonSize, ModalPlacement, Variant},
};

pub(super) use team_picker::{Filter, affiliation};

pub(super) fn heading(book: Book) -> impl IntoElement {
    view()
        .px_3()
        .py_1()
        .gap_1()
        .child(ui::note(move || {
            book.team
                .with(|team| team.as_ref().map(Filter::description).unwrap_or_default())
        }))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("contacts.team.change"))
                        .on_press(move || book.team_open.set(true)),
                )
                .child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("contacts.team.clear"))
                        .on_press(move || book.choose(Place::Saved)),
                ),
        )
}

pub(super) fn picker(book: Book, store: Store) -> impl IntoElement {
    let close = move || book.team_open.set(false);
    let place = book.place.get_untracked();
    let panel = team_picker::panel(
        store,
        book.team.get_untracked(),
        |_| true,
        move |source| match place {
            Place::Local => source.is_none(),
            Place::Account(account) => source == Some(account),
            _ => true,
        },
        move |filter| {
            book.team.set(Some(filter));
            book.choose(Place::Team);
            close();
        },
    );
    ui::modal(
        tr("contacts.team.find"),
        ui::DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        close,
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 580.0))),
            )
            .child(ui::dialog_header(tr("contacts.team.find"), close))
            .child(panel),
    )
}
