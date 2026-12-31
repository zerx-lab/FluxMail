//! Review a sent group message without treating a first reply as an answer
//! from every recipient. No recipient is ever selected for bulk follow-up.

mod audience;
mod checklist;
mod model;
mod register;

use std::rc::Rc;

use fluxmail_proto::MessageSummary;
use nsh_core::prelude::*;

use super::{Editor, Records, Targets, date_text};
use crate::{
    i18n::tr,
    mail_security::clean_invisible_text,
    nav::{Nav, ensure_nav},
    store::{Message, Store},
    ui::{self, ButtonSize, Icon, Variant},
};
pub(super) use checklist::Prepared;
use model::{CHANGED, Person, Review, eligible};

pub(super) fn action(store: Store, state: Records, targets: Targets) -> impl IntoElement {
    let visible = Rc::clone(&targets);
    when(
        move || matches!(visible().as_slice(), [mail] if eligible(store, mail)),
        move || {
            let targets = Rc::clone(&targets);
            ui::menu_item(
                Some(Icon::MailCheck),
                tr("office.replies.action"),
                move || {
                    if let [mail] = targets().as_slice()
                        && eligible(store, mail)
                    {
                        state.show(Editor::Replies(Rc::new(mail.clone())));
                    }
                },
            )
        },
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Waiting,
    Linked,
    Other,
}

impl Filter {
    fn of(person: &Person) -> Self {
        match person.mail {
            Some(mail) if mail.linked => Self::Linked,
            Some(_) => Self::Other,
            None => Self::Waiting,
        }
    }
}

#[derive(Clone, Copy)]
struct Panel {
    state: Records,
    store: Store,
    nav: Nav,
    sent: Stored<Rc<MessageSummary>>,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
    filter: Signal<Filter>,
    term: Signal<String>,
}

fn subject(sent: &MessageSummary) -> String {
    let clean = clean_invisible_text(&sent.subject).replace(char::is_control, " ");
    if clean.trim().is_empty() {
        nsh_core::t!("mail.no_subject")
    } else {
        clean.trim().to_owned()
    }
}

impl Panel {
    fn go(self, review: Rc<Review>, who: Person) {
        if self.busy.get_untracked() || self.error.with_untracked(Option::is_some) {
            return;
        }
        let sent = self.sent.get();
        self.busy.set(true);
        self.store.run_operation(async move {
            let current = model::load(self.store, Rc::clone(&sent)).await;
            // The original dialog may have been closed or replaced.
            if self.busy.try_get() != Some(true)
                || !self.state.matches_mailbox()
                || !self.state.current.with_untracked(|editor| {
                    matches!(editor, Some((_, Editor::Replies(active))) if Rc::ptr_eq(active, &sent))
                })
            {
                return;
            }
            self.busy.set(false);
            let current = match current {
                Ok(fresh) if fresh == review => fresh,
                Ok(_) => {
                    self.error.set(Some(CHANGED));
                    return;
                }
                Err(error) => {
                    self.error.set(Some(error));
                    return;
                }
            };
            if let Some(arrival) = who.mail {
                self.state.current.set(None);
                self.nav.open_message(Some(arrival.mailbox), arrival.id);
                return;
            }
            let Some(sender) = current.sender.clone() else {
                self.error
                    .set(Some(Message::Label("office.replies.missing")));
                return;
            };
            self.state.current.set(None);
            self.nav.open_recipient_follow_up(
                sent.id,
                sender,
                who.address,
                nsh_core::t!("office.replies.subject", subject = subject(&sent)),
                nsh_core::t!("office.replies.text", date = date_text(sent.date)),
            );
        });
    }

    fn row(self, review: Rc<Review>, who: Person) -> AnyElement {
        let open = who.mail.is_some();
        let disabled = !open && review.sender.is_none();
        let address = who.address.clone();
        let role = tr(if who.carbon {
            "compose.cc"
        } else {
            "compose.to"
        })();
        let detail = match who.mail {
            Some(arrival) if arrival.linked => {
                nsh_core::t!("office.replies.linked_date", date = date_text(arrival.date))
            }
            Some(arrival) => {
                nsh_core::t!("office.replies.other_date", date = date_text(arrival.date))
            }
            None => nsh_core::t!("office.replies.no_mail"),
        };
        let description = format!("{role} · {detail}");
        let button = ui::sized_button(
            Variant::Outline,
            ButtonSize::Sm,
            tr(if open {
                "office.replies.open"
            } else {
                "office.replies.write"
            }),
        )
        .accessibility_label(move || {
            let label = if open {
                nsh_core::t!("office.replies.open_label", address = address.clone())
            } else {
                nsh_core::t!("office.replies.write_label", address = address.clone())
            };
            Some(label.into())
        })
        .disabled(move || disabled || self.busy.get() || self.error.with(Option::is_some));
        let link = who.address.clone();
        view()
            .py_2()
            .gap_2()
            .flex_row()
            .items_center()
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap_0p5()
                    .child(ui::group_heading(link))
                    .child(ui::note(description)),
            )
            .child(button.on_press(move || self.go(Rc::clone(&review), who.clone())))
            .into_element()
    }

    fn people(self, review: Rc<Review>) -> impl IntoElement + use<> {
        let waiting = review.people.iter().filter(|p| p.mail.is_none()).count();
        let linked = review
            .people
            .iter()
            .filter(|p| Filter::of(p) == Filter::Linked)
            .count();
        let other = review.people.len().saturating_sub(waiting + linked);
        let skipped = review.skipped;
        let review = stored(review);
        let indices = computed(move || {
            let section = self.filter.get();
            let term = self.term.with(|input| input.trim().to_lowercase());
            review.with(|data| {
                data.people
                    .iter()
                    .enumerate()
                    .filter_map(|(i, person)| {
                        ((section == Filter::All || section == Filter::of(person))
                            && (term.is_empty() || person.address.to_lowercase().contains(&term)))
                        .then_some(i)
                    })
                    .collect::<Vec<_>>()
            })
        });
        let list_ref = element_ref();
        effect(move || {
            if !indices.with(Vec::is_empty) {
                list_ref.scroll_to_index(0, nsh_core::geometry::percentage(0.0), px(0.0), false);
            }
        });
        let sender = review.with(|r| r.sender.clone());
        // The parent can have an auto height while the list is measured.
        // Use a window-relative cap so a long warning stays scrollable and
        // the list retains a complete first row even on a phone.
        let header = scroll()
            .min_h(px(0.0))
            .max_h(|| px((window().height.0 * 0.22).min(180.0)))
            .child(
                view()
                    .gap_2()
                    .child(ui::group_heading(self.sent.with(|sent| subject(sent))).truncate())
                    .child(ui::group_heading(move || {
                        nsh_core::t!(
                            "office.replies.counts",
                            waiting = waiting,
                            linked = linked,
                            other = other
                        )
                    }))
                    .child((skipped > 0).then(|| {
                        ui::note(move || {
                            if skipped == 1 {
                                nsh_core::t!("office.replies.skipped_one")
                            } else {
                                nsh_core::t!("office.replies.skipped", count = skipped)
                            }
                        })
                    }))
                    .child(if let Some(sender) = sender {
                        ui::caption(move || {
                            nsh_core::t!("office.replies.from", address = sender.address.clone())
                        })
                        .truncate()
                        .into_element()
                    } else {
                        ui::caution(tr("office.replies.missing")).into_element()
                    })
                    .child(ui::note(tr("office.replies.hint")))
                    .child(ui::note(tr("office.replies.write_hint"))),
            );
        let controls = view()
            .gap_2()
            .child(ui::search_field(
                "office.replies.search",
                self.term,
                move || self.term.with(|s| !s.is_empty()),
                || {},
                move || self.term.set(String::new()),
            ))
            .child(
                ui::choice(
                    "office.replies.filter",
                    vec![
                        ui::option(Filter::All, "office.replies.all"),
                        ui::option(Filter::Waiting, "office.replies.waiting"),
                        ui::option(Filter::Linked, "office.replies.linked"),
                        ui::option(Filter::Other, "office.replies.other"),
                    ],
                    move || self.filter.get(),
                    move |filter| self.filter.set(filter),
                )
                .disabled(move || self.busy.get()),
            );
        view()
            .flex_1()
            .min_h(px(0.0))
            .gap_2()
            .child(header)
            .child(controls)
            .child(when(
                move || indices.with(Vec::is_empty),
                || ui::note(tr("office.replies.none")),
            ))
            .child(
                nsh_core::element::list(
                    move || indices.with(Vec::len),
                    move |at| {
                        dynamic(move || {
                            let index = indices.with(|options| options.get(at.index()).copied())?;
                            let data = review.get();
                            let who = data.people.get(index)?.clone();
                            Some(self.row(data, who))
                        })
                    },
                )
                .keys(move || indices.get())
                .element_ref(&list_ref)
                .test_id("recipient-reply-list")
                .estimated_item_size(px(80.0))
                .flex_1()
                .min_h(px(0.0)),
            )
    }
}

pub(super) fn dialog(
    store: Store,
    state: Records,
    sent: Rc<MessageSummary>,
) -> impl IntoElement + use<> {
    store.notifications().defer_sync();
    let panel = Panel {
        state,
        store,
        nav: ensure_nav(),
        sent: stored(sent),
        busy: signal(false),
        error: signal(None),
        filter: signal(Filter::All),
        term: signal(String::new()),
    };
    let loaded = resource(
        || Some(()),
        move |(), _| model::load(store, panel.sent.get()),
    );
    let close = move || state.current.set(None);
    let choosing = signal(None::<Rc<Review>>);
    let tracking = signal(false);
    let register = signal(false);
    let checklist = when(
        move || {
            loaded
                .get()
                .is_some_and(|review| review.sender.is_some() && !review.people.is_empty())
        },
        move || {
            ui::sized_button(
                Variant::Primary,
                ButtonSize::Sm,
                tr("office.replies.checklist.open"),
            )
            .disabled(move || {
                panel.busy.get() || panel.error.with(Option::is_some) || loaded.loading()
            })
            .on_press(move || {
                if let Some(review) = untracked(|| loaded.get()) {
                    choosing.set(Some(review));
                }
            })
        },
    );
    let title = tr("office.replies.title");
    let refresh = ui::sized_button(
        Variant::Outline,
        ButtonSize::Sm,
        tr("office.replies.refresh"),
    )
    .disabled(move || panel.busy.get() || loaded.loading())
    .on_press(move || {
        panel.error.set(None);
        loaded.refetch();
    });
    ui::modal(
        title,
        px(640.0),
        ui::ModalPlacement::Adaptive,
        close,
        view()
            .test_id("recipient-replies")
            .min_h(px(0.0))
            .style_when(ui::is_compact, |v| v.flex_1())
            .style_when(
                || !ui::is_compact(),
                |v| v.h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0))),
            )
            .child(ui::dialog_header(title, close))
            .child(
                ui::dialog_body()
                    .flex_1()
                    .min_h(px(0.0))
                    .gap_2()
                    .child(dynamic(move || {
                        if loaded.loading() {
                            return Some(ui::loading_banner("mail.loading").into_element());
                        }
                        if let Some(error) = loaded.error() {
                            return Some(ui::inline_error(error.text()).into_element());
                        }
                        Some(panel.people(loaded.get()?).into_element())
                    }))
                    .child(dynamic(move || {
                        panel
                            .error
                            .get()
                            .map(|e| ui::inline_error(e.text()).into_element())
                    })),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .flex_wrap()
                    .gap_2()
                    .child(refresh)
                    .child(
                        ui::sized_button(
                            Variant::Outline,
                            ButtonSize::Sm,
                            tr("office.decision.open"),
                        )
                        .disabled(move || {
                            panel.busy.get() || loaded.loading() || loaded.error().is_some()
                        })
                        .on_press(move || register.set(true)),
                    )
                    .child(
                        ui::sized_button(
                            Variant::Outline,
                            ButtonSize::Sm,
                            tr("office.reply_by.open"),
                        )
                        .disabled(move || {
                            panel.busy.get() || loaded.loading() || loaded.error().is_some()
                        })
                        .on_press(move || tracking.set(true)),
                    )
                    .child(checklist),
            ))
            .child(when(
                move || register.get(),
                move || register::dialog(panel, move || register.set(false)),
            ))
            .child(when(
                move || tracking.get(),
                move || audience::dialog(panel, move || tracking.set(false)),
            ))
            .child(dynamic(move || {
                let review = choosing.get()?;
                Some(untracked(|| {
                    checklist::dialog(panel, review, move || choosing.set(None))
                }))
            })),
    )
}
