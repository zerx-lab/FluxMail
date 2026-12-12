//! Exact local correspondence from a saved contact or a person card.

use std::rc::Rc;

use fluxmail_proto::{
    Correspondence, CorrespondenceCursor, CorrespondenceDirection, Correspondent, MessageId,
    MessageSummary,
};
use nsh_core::prelude::*;

use super::{
    mail_list::{message_row_data, message_subject},
    mail_reader::correspondence_message_reader,
};
use crate::{
    i18n::tr,
    nav::{CorrespondencePage, CorrespondenceRoute, Nav, ensure_nav},
    store::{Message, Store, use_store},
    ui::{self, ButtonSize, FilterTab, Icon, ModalPlacement, Variant},
};

const RECENT: u32 = 3;
const PAGE_SIZE: u32 = 50;

/// A bounded preview for an embedded contact surface, with a separate full history.
pub(super) fn correspondence(mut addresses: Vec<String>) -> impl IntoElement {
    for address in &mut addresses {
        if address.trim().len() != address.len() {
            *address = address.trim().to_owned();
        }
        address.make_ascii_lowercase();
    }
    addresses.retain(|address| !address.is_empty());
    if addresses.is_empty() {
        return view().into_element();
    }
    addresses.sort_unstable();
    addresses.dedup();
    let addresses: Rc<[String]> = addresses.into();
    let store = use_store();
    let nav = ensure_nav();
    let request_addresses = Rc::clone(&addresses);
    let recent = resource(
        move || Some(store.mail_revision()),
        move |_, _| {
            let request = Correspondence {
                addresses: request_addresses.to_vec(),
                direction: CorrespondenceDirection::All,
                after: None,
                limit: RECENT,
            };
            async move {
                let page = store.correspondence(request).await?;
                Ok::<_, Message>(page.messages.into_iter().map(Rc::new).collect::<Vec<_>>())
            }
        },
    );
    let rows = computed(move || recent.with(|rows| rows.cloned().unwrap_or_default()));
    view()
        .gap_1()
        .child(ui::sidebar_heading(
            tr("contacts.correspondence_recent"),
            Some(
                ui::sized_button(
                    Variant::Ghost,
                    ButtonSize::Sm,
                    tr("contacts.correspondence_show_all"),
                )
                .on_press(move || {
                    nav.open_correspondence(CorrespondencePage::Results(Rc::clone(&addresses)));
                })
                .into_element(),
            ),
        ))
        .child(each(
            rows,
            |row| row.id.get(),
            move |row, _| {
                ui::sidebar_row(
                    Icon::Mail,
                    move || row.with(|m| message_subject(m)),
                    || false,
                )
                .on_press(move || {
                    nav.open_correspondence(CorrespondencePage::Message(
                        row.with_untracked(|message| message.id),
                    ));
                })
                .child(ui::caption(move || {
                    row.with(|message| ui::list_date(message.date))
                }))
            },
        ))
        .child(when(
            move || rows.with(Vec::is_empty),
            move || {
                dynamic(move || {
                    if recent.loading() {
                        ui::loading_banner("contacts.correspondence_loading").into_element()
                    } else if recent.with_error(|error| error.is_some()) {
                        ui::retry_state("contacts.correspondence_failed", move || recent.refetch())
                            .into_element()
                    } else {
                        ui::caption(tr("contacts.correspondence_empty"))
                            .ps_2()
                            .into_element()
                    }
                })
            },
        ))
        .into_element()
}

/// Root-owned overlay. The origin and each lower route stay mounted on a push.
pub(crate) fn correspondence_overlay() -> impl IntoElement {
    let nav = ensure_nav();
    let store = use_store();
    when(
        move || nav.current_correspondence().is_some(),
        move || {
            let back = move || {
                if let Some(key) = nav.current_correspondence() {
                    nav.back_correspondence(key);
                }
            };
            let title = tr("contacts.correspondence");
            let body = view()
                .min_h(px(0.0))
                .child(ui::dialog_header(title, move || nav.close_correspondence()))
                .child(when(
                    move || nav.correspondence_depth() > 1,
                    move || {
                        view().px_4().pt_2().child(
                            ui::sized_icon_label_button(
                                Variant::Ghost,
                                ButtonSize::Sm,
                                Icon::Back,
                                tr("nav.back"),
                            )
                            .self_start()
                            .on_press(back),
                        )
                    },
                ))
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        .relative()
                        .child(overlay_pages(store, nav)),
                );
            let (placement, body) = if is_desktop() {
                (
                    ModalPlacement::Center,
                    body.h(move || px((window().height.0 - 48.0).clamp(0.0, 720.0))),
                )
            } else {
                (ModalPlacement::Fill, body.flex_1())
            };
            ui::modal(title, px(760.0), placement, back, body)
        },
    )
}

fn overlay_pages(store: Store, nav: Nav) -> impl IntoElement {
    each(
        move || nav.correspondence_routes(),
        |route: &CorrespondenceRoute| route.key,
        move |route, _| {
            let CorrespondenceRoute { key, page } = route.get_untracked();
            let hidden = move || nav.current_correspondence() != Some(key);
            let content = match page {
                CorrespondencePage::Results(addresses) => {
                    results(store, nav, addresses).into_element()
                }
                CorrespondencePage::Message(id) => message(store, nav, key, id).into_element(),
            };
            view()
                .absolute()
                .inset_0()
                .style_when(hidden, |style| style.hidden())
                .accessibility_elements_hidden(hidden)
                .child(content)
        },
    )
}

struct History {
    direction: CorrespondenceDirection,
    revision: u64,
    rows: Vec<Rc<MessageSummary>>,
    next: Option<CorrespondenceCursor>,
}

fn results(store: Store, nav: Nav, addresses: Rc<[String]>) -> impl IntoElement {
    let direction = signal(CorrespondenceDirection::All);
    let limit = signal(PAGE_SIZE);
    let cached = stored(None::<Rc<History>>);
    let request_addresses = Rc::clone(&addresses);
    let history = resource(
        move || Some((direction.get(), store.mail_revision(), limit.get())),
        move |(direction, revision, limit), info| {
            let addresses = Rc::clone(&request_addresses);
            async move {
                let (mut rows, mut next) = cached.with(|cached| {
                    cached
                        .as_ref()
                        .filter(|previous| {
                            !info.refetching
                                && previous.direction == direction
                                && previous.revision == revision
                        })
                        .map_or_else(
                            || (Vec::new(), None),
                            |previous| (previous.rows.clone(), previous.next),
                        )
                });
                while rows.is_empty() || next.is_some() {
                    let remaining =
                        limit.saturating_sub(u32::try_from(rows.len()).unwrap_or(u32::MAX));
                    if remaining == 0 {
                        break;
                    }
                    let page = store
                        .correspondence(Correspondence {
                            addresses: addresses.to_vec(),
                            direction,
                            after: next,
                            limit: remaining,
                        })
                        .await?;
                    rows.extend(page.messages.into_iter().map(Rc::new));
                    next = page.next;
                    if next.is_none() {
                        break;
                    }
                }
                let value = Rc::new(History {
                    direction,
                    revision,
                    rows,
                    next,
                });
                cached.replace(Some(Rc::clone(&value)));
                Ok::<_, Message>(value)
            }
        },
    );
    let count = computed(move || {
        history.with(|page| {
            page.filter(|page| page.direction == direction.get())
                .map_or(0, |page| page.rows.len())
        })
    });
    let more = move || {
        history.with(|page| {
            page.is_some_and(|page| page.direction == direction.get() && page.next.is_some())
        })
    };
    let failed = move || history.with_error(|error| error.is_some());
    let filters = [
        (CorrespondenceDirection::All, "contacts.correspondence_all"),
        (
            CorrespondenceDirection::From,
            "contacts.correspondence_from",
        ),
        (CorrespondenceDirection::To, "contacts.correspondence_to"),
    ]
    .into_iter()
    .map(|(value, label)| FilterTab {
        value,
        label,
        count: None,
    })
    .collect();
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(view().px_4().py_2().child(ui::filter_bar(
            filters,
            move || direction.get(),
            move |next| {
                if next != direction.get_untracked() {
                    batch(|| {
                        direction.set(next);
                        limit.set(PAGE_SIZE);
                    });
                }
            },
        )))
        .child(
            when(
                move || count.get() > 0,
                move || history_rows(store, nav, Rc::clone(&addresses), history, count, direction),
            )
            .otherwise(move || {
                dynamic(move || {
                    if history.loading() {
                        ui::loading_state("contacts.correspondence_loading").into_element()
                    } else if failed() {
                        ui::retry_state("contacts.correspondence_failed", move || history.refetch())
                            .into_element()
                    } else {
                        ui::pane_placeholder(
                            Icon::MailOpen,
                            tr("contacts.correspondence_empty"),
                            tr("contacts.correspondence_local"),
                        )
                        .into_element()
                    }
                })
            }),
        )
        .child(when(
            move || count.get() > 0 && failed(),
            move || ui::retry_state("contacts.correspondence_failed", move || history.refetch()),
        ))
        .child(when(more, move || {
            ui::foot_bar(
                ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("mail.load_more"))
                    .busy(move || history.loading())
                    .disabled(move || history.loading() || failed())
                    .on_press(move || {
                        limit.update(|limit| *limit = limit.saturating_add(PAGE_SIZE))
                    }),
            )
        }))
}

fn history_rows(
    store: Store,
    nav: Nav,
    addresses: Rc<[String]>,
    history: Resource<Rc<History>, Message>,
    count: Memo<usize>,
    direction: Signal<CorrespondenceDirection>,
) -> impl IntoElement {
    nsh_core::element::list(
        move || count.get(),
        move |at| {
            let addresses = Rc::clone(&addresses);
            let row = computed(move || {
                history.with(|page| {
                    page.filter(|page| page.direction == direction.get())
                        .and_then(|page| page.rows.get(at.index()))
                        .cloned()
                })
            });
            let data = computed(move || {
                row.with(|row| {
                    row.as_deref()
                        .map_or_else(ui::MessageRowData::default, |message| {
                            history_row_data(store, message, &addresses, direction.get())
                        })
                })
            });
            ui::message_row(
                data,
                || false,
                move || at.index().saturating_add(1) < count.get(),
            )
            .on_press(move || {
                if let Some(id) = row.with_untracked(|row| row.as_ref().map(|row| row.id)) {
                    nav.open_correspondence(CorrespondencePage::Message(id));
                }
            })
        },
    )
    .keys(move || {
        history.with(|page| {
            page.filter(|page| page.direction == direction.get())
                .map_or_else(Vec::new, |page| {
                    page.rows.iter().map(|row| row.id.get()).collect::<Vec<_>>()
                })
        })
    })
    .estimated_item_size(px(104.0))
    .flex_1()
}

fn history_row_data(
    store: Store,
    message: &MessageSummary,
    addresses: &[String],
    direction: CorrespondenceDirection,
) -> ui::MessageRowData {
    let (address, from) = matched_correspondent(message, addresses, direction);
    let mut data = message_row_data(store, message, address, true);
    if address.is_some() {
        let name: &str = data.correspondent.as_ref();
        data.correspondent = SharedString::from(if from {
            nsh_core::t!("contacts.correspondence_row_from", name = name)
        } else {
            nsh_core::t!("contacts.correspondence_row_to", name = name)
        });
    }
    data
}

fn matched_correspondent<'a>(
    message: &'a MessageSummary,
    addresses: &[String],
    direction: CorrespondenceDirection,
) -> (Option<&'a Correspondent>, bool) {
    let matches = |person: &&Correspondent| {
        addresses
            .iter()
            .any(|address| address.eq_ignore_ascii_case(&person.address))
    };
    if direction != CorrespondenceDirection::To
        && let Some(from) = message.from.as_ref().filter(matches)
    {
        return (Some(from), true);
    }
    (message.to.iter().chain(&message.cc).find(matches), false)
}

fn message(store: Store, nav: Nav, key: u64, id: MessageId) -> impl IntoElement {
    let summary = resource(
        move || Some(store.mail_revision()),
        move |_, _| async move { store.message_summary(id).await.map(Rc::new) },
    );
    let unavailable = move || summary.with_error(|error| error == Some(&Message::NotFound));
    let selected = computed(move || summary.with(|loaded| loaded.cloned()));
    let departure = move || nav.back_correspondence(key);
    view().flex_1().min_h(px(0.0)).child(
        when(
            move || !unavailable() && selected.with(Option::is_some),
            move || correspondence_message_reader(store, nav, selected, id, departure),
        )
        .otherwise(move || {
            dynamic(move || {
                if unavailable() {
                    ui::pane_placeholder(
                        Icon::MailOpen,
                        tr("contacts.correspondence_unavailable"),
                        tr("contacts.correspondence_missing_hint"),
                    )
                    .into_element()
                } else if summary.with_error(|error| error.is_some()) {
                    ui::retry_state("mail.list_failed", move || summary.refetch()).into_element()
                } else {
                    ui::loading_state("mail.loading").into_element()
                }
            })
        }),
    )
}
