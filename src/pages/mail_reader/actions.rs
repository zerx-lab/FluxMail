use std::rc::Rc;

use fluxmail_proto::{
    EventStatus, EventTime, EventZone, Invitation, InvitationMethod, InvitationResponse, MessageId,
    MessageSummary, UnsubscribeError, UnsubscribeHint, UnsubscribeMethod,
};
use nsh_core::{element::open_url, prelude::*};

use super::{
    BodyHandle,
    stack::{Focus, Kind, Notice, Weight},
};
use crate::{
    i18n::tr,
    mail_security::{LinkDecision, LinkWarning, clean_invisible_text, inspect_link},
    pages::{calendar_time, reply_delivery},
    store::{Message, PendingReply, Store},
    ui::{self, ButtonSize, Variant},
};

#[derive(Clone, PartialEq)]
struct UnsubscribeChoice {
    method: UnsubscribeMethod,
    warnings: Vec<LinkWarning>,
}

/// The menu item that unsubscribes, the notice that says how it goes, and
/// the dialog that asks first.
pub(super) fn unsubscribing(
    store: Store,
    id: MessageId,
    body: BodyHandle,
    focus: Focus,
) -> (impl IntoElement, Notice, impl IntoElement) {
    use UnsubscribeHint::{Mail, OneClick, Web};

    let owner = Owner::current();
    let pending = signal(None::<UnsubscribeChoice>);
    let progress = signal(None::<&'static str>);
    let done = signal(None::<&'static str>);
    let failure = signal(None::<(UnsubscribeHint, Message)>);
    // A failed network check must not be bypassed by opening the same URL
    // in the browser, even if the user subsequently tries mail and it fails.
    let web_blocked = signal(false);
    let blocked = move || {
        body.with(|b| {
            b.and_then(|b| b.unsubscribe.as_ref())
                .is_some_and(|u| u.blocked)
        })
    };
    let primary = move || {
        body.with(|b| {
            let list = b?.unsubscribe.as_ref()?;
            if list.blocked {
                list.mailto.as_ref().map(|_| Mail)
            } else {
                Some(list.hint())
            }
        })
    };
    let busy = move || progress.with(Option::is_some);
    let disabled = move || busy() || pending.with(Option::is_some);
    let fail = move |attempted, error| {
        if matches!(
            error,
            Message::Unsubscribe(UnsubscribeError::Blocked | UnsubscribeError::Resolution)
        ) {
            web_blocked.try_set(true);
        }
        failure.try_set(Some((attempted, error)));
    };
    let review = move |route| {
        if untracked(disabled) {
            return;
        }
        progress.set(Some("mail.reader.unsubscribe.checking"));
        owner.run(|| {
            spawn(async move {
                let method = match route {
                    OneClick => store.unsubscribe_method(id).await,
                    Mail => store.unsubscribe_mail(id).await,
                    Web => body.with(|b| {
                        let url = b
                            .and_then(|b| b.unsubscribe.as_ref())
                            .and_then(|u| u.url.as_ref());
                        url.map(|url| UnsubscribeMethod::Web { url: url.clone() })
                            .ok_or(Message::Label("mail.reader.unsubscribe.unavailable"))
                    }),
                };
                let choice = method.and_then(|method| {
                    if matches!(method, UnsubscribeMethod::Web { .. })
                        && (blocked() || web_blocked.get_untracked())
                    {
                        return Err(Message::Unsubscribe(UnsubscribeError::Blocked));
                    }
                    unsubscribe_choice(method)
                });
                batch(|| {
                    progress.set(None);
                    match choice {
                        Ok(choice) => pending.set(Some(choice)),
                        Err(error) => fail(route, error),
                    }
                });
            });
        });
    };
    let confirm = move || {
        let Some(choice) = pending.get_untracked() else {
            return;
        };
        batch(|| {
            progress.set(Some("mail.reader.unsubscribe.submitting"));
            pending.set(None);
            failure.set(None);
        });
        store.run_operation(async move {
            let (route, outcome) = match choice.method {
                UnsubscribeMethod::Web { url } => (
                    Web,
                    open_url(url)
                        .await
                        .then_some("mail.reader.unsubscribe.page_opened")
                        .ok_or(Message::Label("mail.reader.unsubscribe.page_failed")),
                ),
                method => {
                    let (route, success) = match method {
                        UnsubscribeMethod::OneClick => {
                            (OneClick, "mail.reader.unsubscribe.request_sent")
                        }
                        _ => (Mail, "mail.reader.unsubscribe.mail_queued"),
                    };
                    (
                        route,
                        store
                            .confirm_unsubscribe(id, method)
                            .await
                            .map(|()| success),
                    )
                }
            };
            batch(|| {
                progress.try_set(None);
                match outcome {
                    Ok(key) => {
                        done.try_set(Some(key));
                        // The result stays to be read; the focus goes on.
                        focus.settled(Kind::Unsubscribe, Weight::Fact);
                    }
                    Err(error) => fail(route, error),
                }
            });
        });
    };

    let unsubscribe = dynamic(move || {
        let route = primary()?;
        done.get().is_none().then(|| {
            ui::menu_item(None, tr("mail.reader.unsubscribe.confirm"), move || {
                review(route)
            })
            .disabled(disabled)
        })
    });
    let feedback = Notice::new(
        Kind::Unsubscribe,
        move || {
            if blocked() && done.with(Option::is_none) {
                return Some(Weight::Warning);
            }
            (busy() || done.with(Option::is_some) || failure.with(Option::is_some))
                .then_some(Weight::Active)
        },
        move || {
            view()
                .gap_1()
                .child(dynamic(move || progress.get().map(|key| ui::note(tr(key)))))
                .child(when(
                    move || blocked() && done.get().is_none(),
                    || ui::inline_error(tr("mail.reader.unsubscribe.blocked")),
                ))
                .child(dynamic(move || done.get().map(|key| ui::note(tr(key)))))
                .child(dynamic(move || {
                    let (attempted, error) = failure.get()?;
                    let (mail, web) = body.with(|b| {
                        let list = b?.unsubscribe.as_ref()?;
                        Some((list.mailto.is_some(), list.url.is_some() && !list.blocked))
                    })?;
                    let show_mail = mail && attempted != Mail && primary() != Some(Mail);
                    let show_web =
                        web && attempted != Web && primary() != Some(Web) && !web_blocked.get();
                    Some(
                        view()
                            .gap_1()
                            .child(ui::inline_error(move || error.text()))
                            .child((show_mail || show_web).then(|| {
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(show_mail.then(|| {
                                        ui::sized_button(
                                            Variant::Outline,
                                            ButtonSize::Sm,
                                            tr("mail.reader.unsubscribe.use_mail"),
                                        )
                                        .disabled(disabled)
                                        .on_press(move || review(Mail))
                                    }))
                                    .child(show_web.then(|| {
                                        ui::sized_button(
                                            Variant::Outline,
                                            ButtonSize::Sm,
                                            tr("mail.reader.unsubscribe.use_web"),
                                        )
                                        .disabled(disabled)
                                        .on_press(move || review(Web))
                                    }))
                            })),
                    )
                }))
        },
    );
    let dialog = dynamic(move || {
        pending.with(|choice| {
            choice.as_ref().map(|choice| {
                untracked(|| unsubscribe_dialog(choice, move || pending.set(None), confirm))
            })
        })
    });
    (unsubscribe, feedback, dialog)
}

fn unsubscribe_choice(method: UnsubscribeMethod) -> Result<UnsubscribeChoice, Message> {
    let (method, warnings) = match method {
        UnsubscribeMethod::Web { url } => match inspect_link(&url, "", None) {
            LinkDecision::Open(url) => (UnsubscribeMethod::Web { url }, Vec::new()),
            LinkDecision::Confirm { url, warnings } => (UnsubscribeMethod::Web { url }, warnings),
            _ => return Err(Message::Label("mail.reader.link_blocked")),
        },
        UnsubscribeMethod::None => {
            return Err(Message::Label("mail.reader.unsubscribe.unavailable"));
        }
        method => (method, Vec::new()),
    };
    Ok(UnsubscribeChoice { method, warnings })
}

fn unsubscribe_dialog(
    choice: &UnsubscribeChoice,
    close: impl Fn() + Copy + 'static,
    confirm: impl Fn() + 'static,
) -> AnyElement {
    let (title, description, action) = match &choice.method {
        UnsubscribeMethod::OneClick => (
            "mail.reader.unsubscribe.one_click_title",
            "mail.reader.unsubscribe.one_click_hint",
            "mail.reader.unsubscribe.confirm",
        ),
        UnsubscribeMethod::Mailto { .. } => (
            "mail.reader.unsubscribe.mail_title",
            "mail.reader.unsubscribe.mail_hint",
            "mail.reader.unsubscribe.send_mail",
        ),
        _ => (
            "mail.reader.unsubscribe.web_title",
            "mail.reader.unsubscribe.web_hint",
            "mail.reader.unsubscribe.open_page",
        ),
    };
    let details = match &choice.method {
        UnsubscribeMethod::Mailto {
            address,
            subject,
            body,
            cc,
        } => Some(
            view()
                .gap_1()
                .child(detail("mail.reader.unsubscribe.to", address))
                .child(
                    (!cc.is_empty()).then(|| detail("mail.reader.unsubscribe.cc", &cc.join(", "))),
                )
                .child(
                    subject
                        .as_deref()
                        .map(|value| detail("mail.reader.unsubscribe.subject", value)),
                )
                .child(
                    body.as_deref()
                        .map(|value| detail("mail.reader.unsubscribe.body", value)),
                )
                .into_element(),
        ),
        UnsubscribeMethod::Web { url } => {
            Some(detail("mail.reader.link_destination", url).into_element())
        }
        _ => None,
    };
    ui::modal(
        tr(title),
        ui::DIALOG_WIDTH,
        ui::ModalPlacement::Center,
        close,
        view()
            .child(ui::dialog_header(tr(title), close))
            .child(
                scroll().max_h(px(288.0)).child(
                    ui::dialog_body()
                        .gap_3()
                        .child(ui::note(tr(description)))
                        .children(
                            choice
                                .warnings
                                .iter()
                                .map(|warning| ui::note(tr(warning.key()))),
                        )
                        .child(details),
                ),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(close))
                    .child(ui::button(Variant::Primary, tr(action)).on_press(confirm)),
            )),
    )
    .into_element()
}

pub(super) fn invitation(
    store: Store,
    id: MessageId,
    body: BodyHandle,
    selected: Memo<Option<Rc<MessageSummary>>>,
    focus: Focus,
) -> Notice {
    let owner = Owner::current();
    let outgoing = computed(move || {
        selected.with(|message| {
            let Some(message) = message.as_ref().filter(|message| message.id == id) else {
                return Vec::new();
            };
            store.with_invitation_replies(message.account, id, <[PendingReply]>::to_vec)
        })
    });
    // The engine records attendance before it announces acceptance or
    // removal. Reload that invitation alone, even if it stayed open behind
    // the calendar. Queueing never changes the underlying invitation.
    let previous = stored(Vec::new());
    effect(move || {
        let ids = outgoing.with(|items| items.iter().map(|item| item.id).collect::<Vec<_>>());
        let departed = previous.with(|known| {
            let gone = known.iter().any(|id| !ids.contains(id));
            *known = ids;
            gone
        });
        if departed {
            untracked(|| body.refresh(owner));
        }
    });
    let replies = computed(move || {
        body.with(|data| {
            let Some(invite) = data.and_then(|body| body.invitation.as_deref()) else {
                return Vec::new();
            };
            outgoing.with(|items| matching_replies(invite, items))
        })
    });
    let sending = signal(false);
    let failure = signal(None::<Message>);
    let respond = move |response| {
        batch(|| {
            failure.set(None);
            sending.set(true);
        });
        store.run_operation(async move {
            let outcome = store.respond_to_invitation(id, response).await;
            if sending.try_get().is_some() {
                batch(|| {
                    if outcome.is_err() {
                        body.refresh(owner);
                    }
                    sending.set(false);
                    if outcome.is_ok() {
                        focus.settled(Kind::Invitation, Weight::Request);
                    }
                    failure.set(outcome.err());
                });
            } else if let Err(error) = outcome {
                store.report("mail.reader.invitation.reply_failed", error);
            }
        });
    };
    let weight = move || {
        body.with(|data| {
            let invite = data?.invitation.as_deref()?;
            Some(if replies.with(|items| !items.is_empty()) {
                Weight::Active
            } else if answerable(invite) && invite.state.response.is_none() {
                Weight::Request
            } else {
                Weight::Offer
            })
        })
    };
    Notice::new(Kind::Invitation, weight, move || {
        dynamic(move || {
            body.with(|data| {
                data.and_then(|b| b.invitation.as_deref()).map(|invite| {
                    invitation_card(
                        store,
                        invite,
                        replies,
                        move || sending.get() || body.loading(),
                        failure,
                        respond,
                    )
                    .into_element()
                })
            })
        })
    })
}

/// Zone names can change in transit. Absolute times compare by instant;
/// an unzoned wall time and a whole date both retain their original kind.
fn same_instance(a: &EventTime, b: &EventTime) -> bool {
    a.seconds == b.seconds
        && a.all_day == b.all_day
        && (a.all_day || (a.zone == EventZone::Floating) == (b.zone == EventZone::Floating))
}

/// A reply to one week can name the original series message. Keep it
/// available for review without treating it as an answer to the series.
fn matching_replies(invite: &Invitation, items: &[PendingReply]) -> Vec<PendingReply> {
    if !answerable(invite) {
        return Vec::new();
    }
    let mut replies = items
        .iter()
        .filter(|item| {
            let reply = &item.reply;
            if reply.uid != invite.uid {
                return false;
            }
            let sequence = match (&invite.recurrence_id, &reply.recurrence_id) {
                (Some(a), Some(b)) if same_instance(a, b) => invite.sequence,
                (None, None) => invite.sequence,
                (None, Some(id)) if invite.recurrence.is_some() => invite
                    .exceptions
                    .iter()
                    .find(|part| {
                        part.recurrence_id
                            .as_ref()
                            .is_some_and(|time| same_instance(id, time))
                    })
                    .map_or(invite.sequence, |part| part.sequence),
                _ => return false,
            };
            reply.sequence == sequence
        })
        .cloned()
        .collect::<Vec<_>>();
    replies.sort_by_key(|item| item.reply.recurrence_id.as_ref().map(|time| time.seconds));
    replies
}

/// Whether the organizer waits for, or would take, an answer.
fn answerable(invite: &Invitation) -> bool {
    invite.method == InvitationMethod::Request
        && !invite.state.cancelled
        && !invite.state.superseded
        && invite.status != Some(EventStatus::Cancelled)
        && invite.organizer.is_some()
}

fn invitation_card(
    store: Store,
    invite: &Invitation,
    replies: Memo<Vec<PendingReply>>,
    busy: impl Fn() -> bool + Copy + 'static,
    failure: Signal<Option<Message>>,
    respond: impl Fn(InvitationResponse) + Copy + 'static,
) -> impl IntoElement {
    let status = invitation_status(invite);
    let confirmed = invite.state.response;
    let instance = invite.recurrence_id.is_some();
    let recurring = invite.recurrence.is_some() || invite.state.unexpanded_recurrence || instance;
    let pending = computed(move || {
        replies.with(|rows| {
            rows.iter()
                .find(|item| item.reply.recurrence_id.is_some() == instance)
                .map(|item| (item.reply.response, item.can_replace()))
        })
    });
    let can_respond = answerable(invite);
    let title: Option<SharedString> = invite
        .summary
        .as_deref()
        .map(clean_invisible_text)
        .map(Into::into);
    let time = calendar_times(invite);
    let organizer = invite.organizer.as_ref().map(|organizer| {
        let address = organizer.address.as_str();
        match organizer
            .name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
        {
            Some(name) => detail(
                "mail.reader.invitation.organizer",
                &format!("{name} <{address}>"),
            ),
            None => detail("mail.reader.invitation.organizer", address),
        }
    });
    ui::card(
        view()
            .gap_2()
            .child(
                text(move || match &title {
                    Some(title) if !title.trim().is_empty() => title.clone(),
                    _ => nsh_core::t!("mail.reader.invitation.title").into(),
                })
                .role(AccessibilityRole::Header)
                .font_weight(FontWeight::SEMIBOLD),
            )
            .child(ui::note(tr(status)))
            .child(
                invite
                    .state
                    .refused
                    .then(|| ui::note(tr("mail.reader.invitation.refused"))),
            )
            .child(time.map(ui::note))
            .child(
                invite
                    .location
                    .as_deref()
                    .map(|value| detail("mail.reader.invitation.location", value)),
            )
            .child(organizer)
            .child(reply_delivery(store, replies, recurring))
            .child(
                (invite.recurrence_id.is_none()
                    && (invite.recurrence.is_some() || invite.state.unexpanded_recurrence))
                    .then(|| {
                        ui::note(tr(if can_respond && invite.state.unexpanded_recurrence {
                            "calendar.reply.original_series"
                        } else {
                            "mail.reader.invitation.repeating"
                        }))
                    }),
            )
            .child(can_respond.then(|| {
                view().flex_row().flex_wrap().gap_2().children(
                    [
                        (
                            InvitationResponse::Accepted,
                            "mail.reader.invitation.accept",
                        ),
                        (
                            InvitationResponse::Tentative,
                            "mail.reader.invitation.tentative",
                        ),
                        (
                            InvitationResponse::Declined,
                            "mail.reader.invitation.decline",
                        ),
                    ]
                    .into_iter()
                    .map(move |(choice, key)| {
                        ui::sized_button(Variant::Outline, ButtonSize::Sm, tr(key))
                            .disabled(move || {
                                busy()
                                    || pending.get().map_or(
                                        confirmed == Some(choice),
                                        |(intent, replaceable)| !replaceable || intent == choice,
                                    )
                            })
                            .on_press(move || respond(choice))
                    }),
                )
            }))
            .child(when(busy, || {
                ui::note(tr("mail.reader.invitation.replying"))
            }))
            .child(when(
                move || failure.with(Option::is_some),
                move || {
                    ui::inline_error(move || {
                        failure.with(|error| error.as_ref().map_or_else(String::new, Message::text))
                    })
                },
            )),
        false,
    )
}

fn invitation_status(invite: &Invitation) -> &'static str {
    if invite.state.cancelled
        || invite.method == InvitationMethod::Cancel
        || invite.status == Some(EventStatus::Cancelled)
    {
        return "mail.reader.invitation.cancelled";
    }
    if invite.state.superseded {
        return "mail.reader.invitation.superseded";
    }
    match (invite.method, invite.state.response) {
        (InvitationMethod::Request, Some(InvitationResponse::Accepted)) => {
            "mail.reader.invitation.accepted"
        }
        (InvitationMethod::Request, Some(InvitationResponse::Tentative)) => {
            "mail.reader.invitation.tentatively_accepted"
        }
        (InvitationMethod::Request, Some(InvitationResponse::Declined)) => {
            "mail.reader.invitation.declined"
        }
        (InvitationMethod::Request, None) => "mail.reader.invitation.pending",
        (InvitationMethod::Reply, _) => "mail.reader.invitation.reply",
        _ => "mail.reader.invitation.event",
    }
}

fn calendar_times(invite: &Invitation) -> Option<String> {
    let start = invite.start.as_ref().or(invite.recurrence_id.as_ref());
    let end = invite.end.as_ref();
    let from = start.and_then(|time| calendar_time(time, false));
    let to = end.and_then(|time| calendar_time(time, time.all_day));
    match (from, to) {
        (Some(from), Some(to)) if from != to => Some(nsh_core::t!(
            "mail.reader.invitation.time_range",
            start = from,
            end = to
        )),
        (Some(from), _) => Some(from),
        (None, Some(to)) => Some(nsh_core::t!("mail.reader.invitation.ends", time = to)),
        _ => None,
    }
}

fn detail(label: &'static str, value: &str) -> View {
    view()
        .gap_0p5()
        .child(ui::note(tr(label)))
        .child(text(clean_invisible_text(value)).selectable(true))
}
