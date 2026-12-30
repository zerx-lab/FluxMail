//! Exact local correspondence from a saved contact or a person card.

use std::rc::Rc;

use fluxmail_proto::{
    Correspondence, CorrespondenceCursor, CorrespondenceDirection, Correspondent, MessageId,
    MessageSummary,
};
use nsh_core::prelude::*;

use super::{
    mail_list::{message_row_data, message_subject},
    mail_reader::standalone_message_reader,
};
use crate::{
    i18n::tr,
    nav::{MailPage, MailRoute, Nav, Tab, ensure_nav},
    store::{Message, Store, provide_surface_shown, use_store},
    ui::{self, ButtonSize, FilterTab, Icon, PaneSurface, Variant},
};

/// How many messages a person card previews.
pub(super) const RECENT_BRIEF: u32 = 3;
/// How many messages a contact's own page previews.
pub(super) const RECENT_CARD: u32 = 6;
const PAGE_SIZE: u32 = 50;

/// A preview of up to `limit` messages for an embedded contact surface,
/// with a separate full history.
pub(super) fn correspondence(
    mut addresses: Vec<String>,
    limit: u32,
    on_navigate: impl Fn() + Copy + 'static,
) -> impl IntoElement {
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
    let row_addresses = Rc::clone(&addresses);
    let recent = resource(
        move || Some(store.mail_revision()),
        move |_, _| {
            let request = Correspondence {
                addresses: request_addresses.to_vec(),
                direction: CorrespondenceDirection::All,
                account: None,
                exclude_thread: None,
                after: None,
                limit,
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
        .child(ui::contacts::heading(
            tr("contacts.correspondence_recent"),
            Some(
                ui::sized_button(
                    Variant::Ghost,
                    ButtonSize::Sm,
                    tr("contacts.correspondence_show_all"),
                )
                .on_press(move || {
                    on_navigate();
                    nav.open_search(Rc::clone(&addresses));
                })
                .into_element(),
            ),
        ))
        .child(each(
            rows,
            |row| row.id.get(),
            move |row, _| {
                let addresses = Rc::clone(&row_addresses);
                let data = computed(move || row.with(|message| exchange(message, &addresses)));
                ui::contacts::exchange_row(data).on_press(move || {
                    let message = row.get_untracked();
                    on_navigate();
                    nav.open_reader(message.id, message_subject(&message));
                })
            },
        ))
        // A failed refresh keeps the rows it had, and says so under them.
        .child(when(
            move || rows.with(Vec::is_empty) || recent.with_error(|error| error.is_some()),
            move || {
                dynamic(move || {
                    if recent.loading() {
                        ui::loading_banner("contacts.correspondence_loading").into_element()
                    } else if recent.with_error(|error| error.is_some()) {
                        ui::retry_state("contacts.correspondence_failed", move || recent.refetch())
                            .into_element()
                    } else {
                        ui::caption(tr("contacts.correspondence_empty")).into_element()
                    }
                })
            },
        ))
        .into_element()
}

/// Without a workbench, a page takes the whole surface rather than a dialog.
pub(crate) fn standalone_mail_pages() -> impl IntoElement {
    let nav = ensure_nav();
    let store = use_store();
    when(
        move || nav.standalone_page().is_some(),
        move || {
            view()
                .absolute()
                .inset_0()
                .child(mail_pages(store, nav, false))
        },
    )
}

/// Keys keep search pagination, filter selection and scroll position alive when
/// a reader opens. Removing the tab releases its resources.
pub(super) fn mail_pages(store: Store, nav: Nav, tabbed: bool) -> impl IntoElement {
    each(
        move || nav.mail_routes(),
        |route: &MailRoute| route.key,
        move |route, _| {
            let MailRoute { key, page, .. } = route.get_untracked();
            let hidden = move || {
                if tabbed {
                    nav.active() != Tab::MailPage(key)
                } else {
                    nav.standalone_page() != Some(key)
                }
            };
            provide_surface_shown(move || !hidden());
            let phone = !tabbed && untracked(ui::is_compact);
            if phone {
                ui::phone::provide_phone_shell();
            }
            let back = move || {
                ui::sized_icon_label_button(
                    Variant::Ghost,
                    ButtonSize::Sm,
                    Icon::Back,
                    tr("nav.back"),
                )
                .on_press(move || nav.close_mail_page(key))
            };
            let content = match page {
                MailPage::Search(addresses) => {
                    let scope = addresses.join(", ");
                    let pane = ui::pane(PaneSurface::Mailbox, tr("mail.search_results")).subtitle(
                        move || {
                            nsh_core::t!("mail.correspondence_with", addresses = scope.as_str())
                        },
                    );
                    let pane = if phone {
                        pane.back("nav.back", move || nav.close_mail_page(key))
                    } else {
                        pane.actions(back())
                    };
                    // A phone's page reaches the screen's bottom edge.
                    pane.content(
                        view()
                            .flex_1()
                            .min_h(px(0.0))
                            .when(phone, |page| page.pb_safe_area())
                            .child(results(store, nav, addresses)),
                    )
                }
                MailPage::Reader(id) => {
                    let pane = ui::pane(PaneSurface::Reader, tr("mail.message"));
                    // A phone's reader brings its own bar.
                    let pane = if tabbed || phone {
                        pane.untitled()
                    } else {
                        pane.actions(back())
                    };
                    pane.content(message(store, nav, key, id))
                }
            };
            view()
                .flex_1()
                .min_h(px(0.0))
                .style_when(hidden, |style| style.hidden())
                .accessibility_elements_hidden(hidden)
                .child(ui::sheet(content))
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
                            account: None,
                            exclude_thread: None,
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
    let loading_more = move || {
        history.loading() && u32::try_from(count.get()).is_ok_and(|count| count < limit.get())
    };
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
            ui::ButtonSize::Md,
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
                move || {
                    let end = view().pb(ui::phone::foot_room()).child(when(more, move || {
                        ui::list_end(ui::load_more_button(
                            loading_more,
                            move || history.loading() || failed(),
                            move || {
                                limit.update(|limit| *limit = limit.saturating_add(PAGE_SIZE));
                            },
                        ))
                    }));
                    history_rows(store, nav, Rc::clone(&addresses), history, count, direction)
                        .footer(end)
                },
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
}

fn history_rows(
    store: Store,
    nav: Nav,
    addresses: Rc<[String]>,
    history: Resource<Rc<History>, Message>,
    count: Memo<usize>,
    direction: Signal<CorrespondenceDirection>,
) -> List {
    // The arrow keys move through the rows while one has the keyboard; Return
    // presses the focused one.
    let list_ref = element_ref();
    let focused = stored(None::<usize>);
    let focus_target = signal(None::<usize>);
    if is_desktop() {
        let list_focused = signal(false);
        list_ref.on_focus_in(move || list_focused.set(true));
        list_ref.on_focus_out(move || list_focused.set(false));
        let step = move |delta: isize| {
            let Some(to) = focused
                .get()
                .and_then(|from| from.checked_add_signed(delta))
                .filter(|to| *to < count.get_untracked())
            else {
                return;
            };
            focus_target.set(Some(to));
            if let Ok(index) = u32::try_from(to) {
                list_ref.scroll_to_index(
                    index,
                    nsh_core::geometry::percentage(0.5),
                    px(0.0),
                    false,
                );
            }
        };
        effect(move || {
            if list_focused.get() {
                let options = KeyOptions {
                    when: nsh_core::keymap::When::NotEditing,
                    repeat: true,
                    for_focus: true,
                    ..Default::default()
                };
                on_key_with("down", options, move |_| step(1));
                on_key_with("up", options, move |_| step(-1));
            }
        });
    }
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
            let divider = move || at.index().saturating_add(1) < count.get();
            let button = if is_desktop() {
                ui::search_message_row(data, || false, divider)
            } else {
                ui::message_row(data, || false, divider, None)
            };
            let open = move || {
                if let Some(message) = row.get_untracked() {
                    nav.open_reader(message.id, message_subject(&message));
                }
            };
            let button = button.on_press(open);
            if !is_desktop() {
                return button.into_element();
            }
            let handle = element_ref();
            handle.on_focus_in(move || {
                focused.replace(Some(at.index()));
            });
            effect(move || {
                if focus_target.get() == Some(at.index()) {
                    handle.focus();
                    focus_target.set(None);
                }
            });
            ui::context_menu(view().child(button.element_ref(&handle)))
                .child(ui::menu_item(
                    Some(Icon::MailOpen),
                    tr("contacts.correspondence_open"),
                    open,
                ))
                .into_element()
        },
    )
    .element_ref(&list_ref)
    .keys(move || {
        history.with(|page| {
            page.filter(|page| page.direction == direction.get())
                .map_or_else(Vec::new, |page| {
                    page.rows.iter().map(|row| row.id.get()).collect::<Vec<_>>()
                })
        })
    })
    .estimated_item_size(if is_desktop() {
        px(56.0)
    } else {
        ui::MessageRowData::envelope_height()
    })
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

/// A preview row: the subject, then who it came from or went to and how it
/// starts.
fn exchange(message: &MessageSummary, addresses: &[String]) -> ui::contacts::Exchange {
    let (person, from) = matched_correspondent(message, addresses, CorrespondenceDirection::All);
    let who = person.map(|person| {
        let name = person
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(&person.address);
        if from {
            nsh_core::t!("contacts.correspondence_row_from", name = name)
        } else {
            nsh_core::t!("contacts.correspondence_row_to", name = name)
        }
    });
    let mut detail = who.unwrap_or_default();
    let mut words = message.preview.iter().flat_map(|p| p.split_whitespace());
    if let Some(first) = words.next() {
        if !detail.is_empty() {
            detail.push_str(" · ");
        }
        detail.push_str(first);
        for word in words {
            detail.push(' ');
            detail.push_str(word);
        }
    }
    ui::contacts::Exchange {
        subject: message_subject(message),
        detail: detail.into(),
        date: ui::list_date(message.date),
        outgoing: person.is_some() && !from,
        attachment: message.has_attachments == Some(true),
    }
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
    let departure = move || nav.close_mail_page(key);
    let in_front = move || {
        if is_desktop() {
            nav.active() == Tab::MailPage(key)
        } else {
            nav.standalone_page() == Some(key)
        }
    };
    view().flex_1().min_h(px(0.0)).child(
        when(
            move || !unavailable() && selected.with(Option::is_some),
            move || {
                standalone_message_reader(store, nav, selected, id, in_front, in_front, departure)
            },
        )
        .otherwise(move || {
            let bar = ui::phone::in_phone_shell()
                .then(|| super::mail_reader::phone_back_bar(departure, view()));
            view().flex_1().child(bar).child(dynamic(move || {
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
            }))
        }),
    )
}
