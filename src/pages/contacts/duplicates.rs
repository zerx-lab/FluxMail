//! Review matching addresses in one book using the normal contact list.
//! Every card stays separate and keeps its own edit and delete actions.

use fluxmail_proto::{ContactId, ContactSummary};
use nsh_core::prelude::*;

use super::{Book, Place};
use crate::{
    i18n::tr,
    store::Store,
    ui::{self, ButtonSize, Variant},
};

pub(super) fn source(store: Store, row: &ContactSummary) -> String {
    let Some(source) = &row.source else {
        return tr("book.local")();
    };
    let account = store
        .accounts()
        .into_iter()
        .find(|account| account.id == source.account)
        .map(|account| account.address.to_string())
        .unwrap_or_default();
    [account.as_str(), source.addressbook.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(super) fn heading(book: Book, total: impl Fn() -> u32 + Copy + 'static) -> impl IntoElement {
    dynamic(move || {
        if let Some((_, address)) = book.duplicate_focus.get() {
            return view()
                .px_4()
                .py_2()
                .gap_1()
                .items_start()
                .child(ui::note(move || {
                    nsh_core::t!("book.duplicates.focus", address = &address)
                }))
                .child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("book.duplicates.all"))
                        .on_press(move || book.choose(Place::Duplicates)),
                )
                .into_element();
        }
        if total() == 0 {
            return view().into_element();
        }
        view()
            .px_4()
            .py_2()
            .child(ui::note(tr("book.duplicates.hint")))
            .into_element()
    })
}

/// Include the entire address in the button name, even when a narrow
/// column truncates its visible label. Multi-address cards can have
/// distinct sets of matches, so offer each address separately.
pub(super) fn links(book: Book, id: ContactId) -> impl IntoElement {
    dynamic(move || {
        if book.place.get() != Place::Duplicates || book.duplicate_focus.with(Option::is_some) {
            return None;
        }
        let addresses = book
            .duplicate_addresses
            .with(|matches| matches.get(&id).cloned())?;
        Some(
            view()
                .gap_1()
                .items_start()
                .children(addresses.into_iter().map(move |address| {
                    let title = address.clone();
                    let accessible = address.clone();
                    ui::sized_button(Variant::Outline, ButtonSize::Sm, move || {
                        nsh_core::t!("book.duplicates.review", address = &title)
                    })
                    .accessibility_label(move || {
                        Some(SharedString::from(nsh_core::t!(
                            "book.duplicates.review",
                            address = &accessible
                        )))
                    })
                    .max_w_full()
                    .on_press(move || {
                        batch(|| {
                            book.choose(Place::Duplicates);
                            book.duplicate_focus.set(Some((id, address.clone())));
                        });
                    })
                })),
        )
    })
}
