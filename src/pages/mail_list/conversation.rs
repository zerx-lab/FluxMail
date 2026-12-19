use std::{cmp::Reverse, rc::Rc};

use fluxmail_proto::{
    AccountId, Correspondence, CorrespondenceCursor, CorrespondenceDirection, Event, MessageId,
    MessageSummary, SearchCursor, ServerSettings, ThreadId,
};
use nsh_base::ButtonElement;
use nsh_core::{element::list, prelude::*};

use super::{MailWorkspace, message_row_data, message_subject};
use crate::{
    i18n::tr,
    nav::{Nav, Tab},
    store::Store,
    ui::{self, ButtonSize, Variant},
};

pub(in crate::pages) fn conversation(
    store: Store,
    nav: Nav,
    id: MessageId,
    selected: Memo<Option<Rc<MessageSummary>>>,
) -> AnyElement {
    let source = computed(move || {
        selected.with(|row| {
            row.as_ref().map(|row| {
                let sender = row
                    .from
                    .as_ref()
                    .map(|from| from.address.trim())
                    .filter(|address| !address.is_empty())
                    .map(str::to_owned);
                (row.thread, row.account, sender)
            })
        })
    });
    // A server sync can merge threads without changing the open message.
    dynamic(move || {
        source.get().map(|(thread, account, address)| {
            untracked(|| {
                let sender = address.map(stored);
                let conversation = history(store, nav, id, selected, thread, account, None);
                let related = sender
                    .map(|sender| history(store, nav, id, selected, thread, account, Some(sender)));
                view()
                    .gap_2()
                    .child(conversation)
                    .child(related)
                    .child(server_actions(store, account, thread, sender))
            })
        })
    })
    .into_element()
}

/// Whether `a` and `b` read as copies of one message in two folders of an
/// account (Gmail labels): pages from the engine list one of them, while
/// events name every copy.
fn copies(a: &MessageSummary, b: &MessageSummary) -> bool {
    a.id != b.id
        && a.account == b.account
        && a.thread == b.thread
        && a.date == b.date
        && a.subject == b.subject
        && a.from.as_ref().map(|from| &from.address) == b.from.as_ref().map(|from| &from.address)
}

fn history(
    store: Store,
    nav: Nav,
    id: MessageId,
    open: Memo<Option<Rc<MessageSummary>>>,
    thread: ThreadId,
    account: AccountId,
    sender: Option<Stored<String>>,
) -> AnyElement {
    let workspace = use_context::<MailWorkspace>();
    let (test_id, title, failed_label) = if sender.is_some() {
        (
            "mail-sender-history",
            "mail.thread.sender",
            "mail.thread.sender_failed",
        )
    } else {
        (
            "mail-conversation",
            "mail.thread.title",
            "mail.thread.failed",
        )
    };
    let matches = move |row: &MessageSummary| {
        if let Some(sender) = sender {
            row.account == account
                && row.thread != thread
                && !row.flags.draft
                && row.from.as_ref().is_some_and(|from| {
                    sender.with(|address| from.address.eq_ignore_ascii_case(address))
                })
        } else {
            row.thread == thread && row.id != id
        }
    };
    let rows = signal(Vec::<MessageSummary>::new());
    let count = computed(move || rows.with(Vec::len));
    let after = signal(None::<CorrespondenceCursor>);
    let page = resource(
        move || Some(after.get()),
        move |cursor, info| async move {
            let page = if let Some(sender) = sender {
                store
                    .correspondence(Correspondence {
                        addresses: vec![sender.with(|address| address.clone())],
                        direction: CorrespondenceDirection::From,
                        account: Some(account),
                        exclude_thread: Some(thread),
                        after: cursor,
                        limit: SENDER_PAGE,
                    })
                    .await?
            } else {
                store.conversation(thread, id, cursor).await?
            };
            rows.update(|rows| {
                // A refresh replaces only the last page. Earlier pages have
                // already received the deltas and keep their scroll position.
                if info.refetching {
                    let keep = cursor.map_or(0, |anchor| {
                        rows.partition_point(|row| (row.date, row.id) >= (anchor.date, anchor.id))
                    });
                    rows.truncate(keep);
                }
                rows.extend(page.messages);
            });
            Ok::<_, crate::store::Message>(page.next)
        },
    );
    let subscription = store.subscribe_events(move |event| {
        match event {
            Event::MessagesUpserted(changes) => {
                if !changes.iter().any(matches)
                    && !rows.with_untracked(|rows| {
                        rows.iter()
                            .any(|old| changes.iter().any(|row| row.id == old.id))
                    })
                {
                    return;
                }
                // Even the page being refetched stays clickable. Apply moves
                // and security flags now; only insert unseen rows before
                // the cursor, where the refresh won't reach them.
                let anchor = after.get_untracked();
                rows.update(|rows| {
                    let mut reorder = false;
                    for row in changes {
                        if let Some(index) = rows.iter().position(|old| old.id == row.id) {
                            if !matches(row) {
                                rows.remove(index);
                            } else if let Some(old) = rows.get_mut(index) {
                                reorder |= old.date != row.date;
                                old.clone_from(row);
                            }
                        } else if anchor.is_some_and(|a| (row.date, row.id) >= (a.date, a.id))
                            && matches(row)
                            && !rows.iter().any(|old| copies(old, row))
                            && !open.with_untracked(|open| {
                                open.as_ref().is_some_and(|open| copies(open, row))
                            })
                        {
                            rows.push(row.clone());
                            reorder = true;
                        }
                    }
                    if reorder {
                        rows.sort_unstable_by_key(|row| Reverse((row.date, row.id)));
                    }
                });
            }
            Event::MessagesRemoved { ids } => {
                if !page.loading()
                    && !rows.with_untracked(|rows| rows.iter().any(|row| ids.contains(&row.id)))
                {
                    return;
                }
                rows.update(|rows| rows.retain(|row| !ids.contains(&row.id)));
            }
            Event::MailboxesChanged {
                account: changed,
                mailboxes,
            } if *changed == account => {
                rows.update(|rows| {
                    rows.retain(|row| mailboxes.iter().any(|folder| folder.id == row.mailbox))
                });
            }
            _ => return,
        }
        page.refetch();
    });
    cleanup(move || store.unsubscribe_event(subscription));
    let failed = move || page.with_error(|error| error.is_some());
    let more = move || page.get().flatten().is_some();
    let advance = move || {
        if !page.loading()
            && !failed()
            && let Some(next) = page.get().flatten()
        {
            after.set(Some(next));
        }
    };
    let select = move |message: &MessageSummary| {
        if nav.active() == Tab::Mail
            && let Some(ws) = workspace
        {
            let list = ws.list;
            if list.mail_list_only() {
                nav.open_reader(message.id, message_subject(message));
                return;
            }
            batch(|| {
                nav.clear_pending_message();
                list.batch.clear();
                list.read_summary(Rc::new(message.clone()));
                nav.show_message();
            });
        } else {
            nav.open_reader(message.id, message_subject(message));
        }
    };
    // The conversation is part of the message, so it stays spread and pages
    // in as the reader nears its end. The sender's other mail is a side
    // trail: it starts piled up and pages only when asked.
    let piled = sender.is_some();
    let expanded = signal(!piled);
    let rows_list = move || {
        let rows_list = list(
            move || count.get(),
            move |at| {
                history_row(
                    store,
                    rows,
                    move || at.index(),
                    move || at.index() + 1 < count.get(),
                    select,
                )
            },
        )
        .keys(move || rows.with(|rows| rows.iter().map(|row| row.id.get()).collect::<Vec<_>>()))
        .estimated_item_size(ui::MessageRowData::envelope_height())
        .viewport(ListViewport::Parent);
        if piled {
            rows_list
        } else {
            rows_list.on_load_more(advance)
        }
    };
    let heading = move || {
        let toggle = when(
            move || count.get() > 1 || more(),
            move || {
                ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                    if expanded.get() {
                        tr("mail.thread.sender_collapse")()
                    } else {
                        tr("mail.thread.sender_expand")()
                    }
                })
                .on_press(move || expanded.update(|open| *open = !*open))
            },
        );
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .child(ui::caption(tr(title)).role(AccessibilityRole::Header))
            .child(piled.then_some(toggle))
    };
    let content = move || {
        if !piled {
            return rows_list().into_element();
        }
        view()
            .child(when(
                move || expanded.get(),
                move || ui::mail_spread(rows_list()),
            ))
            .child(when(
                move || !expanded.get(),
                move || {
                    ui::mail_stack(
                        move || count.get().saturating_sub(1),
                        move |depth| {
                            ui::mail_page(history_data(store, rows, move || depth), depth)
                                .on_press(move || open_at(rows, depth, select))
                        },
                        history_row(store, rows, || 0, || false, select),
                    )
                },
            ))
            .into_element()
    };
    when(
        move || count.get() > 0 || failed() || more(),
        move || {
            view()
                .test_id(test_id)
                .gap_1()
                .child(when(
                    move || count.get() > 0,
                    move || view().gap_1().child(heading()).child(content()),
                ))
                .child(when(
                    move || page.loading() && (expanded.get() || count.get() == 0),
                    || ui::loading_banner("mail.thread.loading"),
                ))
                .child(when(failed, move || {
                    ui::retry_state(failed_label, move || page.refetch())
                }))
                .child(when(
                    move || expanded.get() && !page.loading() && !failed() && more(),
                    move || {
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("mail.load_more"))
                            .on_press(advance)
                    },
                ))
        },
    )
    .into_element()
}

/// How many of the sender's other messages one page brings.
const SENDER_PAGE: u32 = 10;

/// What the history shows of the message at `index` in `rows`: its
/// envelope, not its text.
fn history_data(
    store: Store,
    rows: Signal<Vec<MessageSummary>>,
    index: impl Fn() -> usize + 'static,
) -> Memo<ui::MessageRowData> {
    computed(move || {
        rows.with(|rows| {
            rows.get(index())
                .map_or_else(ui::MessageRowData::default, |message| {
                    let mut data = message_row_data(store, message, message.from.as_ref(), false);
                    data.preview = None;
                    data
                })
        })
    })
}

/// Opens the message at `index` in `rows`.
fn open_at(rows: Signal<Vec<MessageSummary>>, index: usize, select: impl Fn(&MessageSummary)) {
    rows.with_untracked(|rows| {
        if let Some(message) = rows.get(index) {
            select(message);
        }
    });
}

/// The history row of the message at `index` in `rows`, opening it on press.
/// Without a text line it is only as tall as its envelope, which its list
/// estimates.
fn history_row(
    store: Store,
    rows: Signal<Vec<MessageSummary>>,
    index: impl Fn() -> usize + Copy + 'static,
    separated: impl Fn() -> bool + Copy + 'static,
    select: impl Fn(&MessageSummary) + Copy + 'static,
) -> ButtonElement {
    let data = history_data(store, rows, index);
    ui::message_row(data, || false, separated, None)
        .min_h(ui::MessageRowData::envelope_height())
        .accessibility_label(move || data.with(|value| Some(value.subject.clone())))
        .on_press(move || open_at(rows, index(), select))
}

fn server_actions(
    store: Store,
    account: AccountId,
    thread: ThreadId,
    sender: Option<Stored<String>>,
) -> impl IntoElement {
    let can_fetch = move || {
        store.accounts().iter().any(|candidate| {
            candidate.id == account
                && candidate
                    .settings
                    .as_ref()
                    .is_some_and(|settings| !matches!(settings, ServerSettings::Pop3(_)))
        })
    };
    let next = signal(None::<SearchCursor>);
    let busy = signal(None::<bool>);
    let status = signal(None::<&'static str>);
    let fetch = move |sender_search: bool| {
        if busy.get_untracked().is_some() {
            return;
        }
        busy.set(Some(sender_search));
        status.set(None);
        spawn(async move {
            let result = if let Some(address) = sender.filter(|_| sender_search) {
                store
                    .fetch_sender_history(
                        account,
                        address.with(|s| s.clone()),
                        next.get_untracked(),
                    )
                    .await
                    .map(|cursor| {
                        let more = cursor.is_some();
                        next.set(cursor);
                        if more {
                            "mail.thread.sender_more"
                        } else {
                            "mail.thread.sender_done"
                        }
                    })
            } else {
                store
                    .fetch_conversation(thread)
                    .await
                    .map(|()| "mail.thread.done")
            };
            match result {
                Ok(label) => status.set(Some(label)),
                Err(error) => {
                    let label = if sender_search {
                        "mail.thread.sender_fetch_failed"
                    } else {
                        "mail.thread.fetch_failed"
                    };
                    status.set(Some(label));
                    store.report(label, error);
                }
            }
            busy.set(None);
        });
    };
    when(can_fetch, move || {
        view()
            .gap_1()
            .items_center()
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .justify_center()
                    .gap_1()
                    .child(
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("mail.thread.fetch"))
                            .busy(move || busy.get() == Some(false))
                            .disabled(move || busy.get().is_some())
                            .on_press(move || fetch(false)),
                    )
                    .child(sender.map(|_| {
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                            nsh_core::t!(if next.with(Option::is_some) {
                                "mail.thread.sender_continue"
                            } else {
                                "mail.thread.sender_fetch"
                            })
                        })
                        .busy(move || busy.get() == Some(true))
                        .disabled(move || busy.get().is_some())
                        .on_press(move || fetch(true))
                    })),
            )
            .child(dynamic(move || {
                status.get().map(|label| ui::caption(tr(label)))
            }))
    })
}
