use std::rc::Rc;

use fluxmail_proto::{MessageId, ServerSettings, ThreadNode};
use nsh_core::{element::list, prelude::*};

use super::{MailWorkspace, message_row_data, message_subject};
use crate::{
    i18n::tr,
    nav::{Nav, Tab},
    store::Store,
    ui::{self, ButtonSize, Variant},
};

const ROW_HEIGHT: u16 = 64;

pub(in crate::pages) fn conversation(store: Store, nav: Nav, id: MessageId) -> AnyElement {
    let workspace = use_context::<MailWorkspace>();
    let summary = resource(
        move || Some((id, store.mail_revision())),
        move |(id, _), _| async move {
            store
                .message_summary(id)
                .await
                .map(|message| (message.thread, message.account))
        },
    );
    let thread = resource(
        move || {
            if summary.with_error(|error| error.is_some()) {
                return None;
            }
            summary
                .get()
                .map(|(thread, _)| (thread, store.mail_revision()))
        },
        move |(thread, _), _| async move { store.conversation(thread).await.map(Rc::new) },
    );
    let can_fetch = computed(move || {
        summary.get().is_some_and(|(_, account)| {
            store.accounts().iter().any(|candidate| {
                candidate.id == account
                    && candidate
                        .settings
                        .as_ref()
                        .is_some_and(|settings| !matches!(settings, ServerSettings::Pop3(_)))
            })
        })
    });
    let count = computed(move || {
        thread.with(|nodes| {
            nodes
                .filter(|nodes| nodes.iter().any(|node| node.message.id == id))
                .map_or(0, |nodes| nodes.len())
        })
    });
    let retry = move || {
        summary.with_error(|error| error.is_some()) || thread.with_error(|error| error.is_some())
    };
    let busy = signal(false);
    let fetch = move || {
        if busy.get_untracked() || !can_fetch.get_untracked() {
            return;
        }
        let Some((thread_id, _)) = summary.get() else {
            return;
        };
        busy.set(true);
        spawn(async move {
            match store.fetch_conversation(thread_id).await {
                Ok(()) => thread.refetch(),
                Err(error) => store.report("mail.thread.fetch_failed", error),
            }
            busy.set(false);
        });
    };
    let select = move |node: &ThreadNode| {
        let message = &node.message;
        if message.id == id {
            return;
        }
        if nav.active() == Tab::Mail
            && let Some(ws) = workspace
        {
            let list = ws.list;
            if !list.mail_list_only()
                && list
                    .visible
                    .with_untracked(|rows| rows.iter().any(|row| row.id == message.id))
            {
                batch(|| {
                    nav.clear_pending_message();
                    list.batch.clear();
                    list.set_selection(Some(message.id));
                    nav.show_message();
                });
                return;
            }
            nav.open_message(Some(message.mailbox), message.id);
        } else {
            nav.open_reader(message.id, message_subject(message));
        }
    };
    when(
        move || count.get() > 1 || can_fetch.get() || retry(),
        move || {
            view()
                .test_id("mail-conversation")
                .px_4()
                .pb_2()
                .gap_1()
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(ui::caption(tr("mail.thread.title")).role(AccessibilityRole::Header))
                        .child(when(can_fetch, move || {
                            ui::sized_button(
                                Variant::Ghost,
                                ButtonSize::Sm,
                                tr("mail.thread.fetch"),
                            )
                            .busy(busy)
                            .disabled(move || busy.get() || summary.loading())
                            .on_press(fetch)
                        })),
                )
                .child(when(retry, move || {
                    ui::retry_state("mail.thread.failed", move || {
                        if summary.with_error(|error| error.is_some()) {
                            summary.refetch();
                        } else {
                            thread.refetch();
                        }
                    })
                }))
                .child(when(
                    move || count.get() > 1,
                    move || {
                        list(
                            move || count.get(),
                            move |at| {
                                let node = computed(move || {
                                    thread.with(|nodes| {
                                        nodes
                                            .and_then(|nodes| nodes.get(at.index()))
                                            .map(|node| node.message.id)
                                    })
                                });
                                let data = computed(move || {
                                    thread.with(|nodes| {
                                        nodes.and_then(|nodes| nodes.get(at.index())).map_or_else(
                                            ui::MessageRowData::default,
                                            |node| {
                                                let mut data = message_row_data(
                                                    store,
                                                    &node.message,
                                                    node.message.from.as_ref(),
                                                    false,
                                                );
                                                data.preview = None;
                                                data
                                            },
                                        )
                                    })
                                });
                                ui::message_row(
                                    data,
                                    move || node.get() == Some(id),
                                    move || at.index() + 1 < count.get(),
                                )
                                .accessibility_label(move || {
                                    data.with(|value| Some(value.subject.clone()))
                                })
                                .on_press(move || {
                                    if let Some(nodes) = thread.get()
                                        && let Some(node) = nodes.get(at.index())
                                    {
                                        select(node);
                                    }
                                })
                            },
                        )
                        .keys(move || {
                            thread.with(|nodes| {
                                nodes.map_or_else(Vec::new, |nodes| {
                                    nodes
                                        .iter()
                                        .take(count.get())
                                        .map(|node| node.message.id.get())
                                        .collect()
                                })
                            })
                        })
                        .estimated_item_size(px(f32::from(ROW_HEIGHT)))
                        .h(move || {
                            px(f32::from(
                                u16::try_from(count.get().min(3)).unwrap_or(3) * ROW_HEIGHT,
                            ))
                        })
                    },
                ))
        },
    )
    .into_element()
}
