//! Mail and new meeting drafts based on one occurrence. Only the dedicated
//! organizer review can submit a change to a verified invitation.

mod checkin;
mod options;
mod people;
mod proposal;
pub(super) mod revision;
#[cfg(test)]
mod tests;

use std::{collections::HashSet, rc::Rc};

use fluxmail_proto::{
    AttachmentContent, Calendar, CalendarKind, CalendarOccurrence, EventStatus, EventTime,
    EventZone, InvitationMethod, NewAttachment, NewInvitation,
};
use jiff::Timestamp;
use nsh_core::prelude::*;

use super::{
    Planner,
    model::{self, When},
    moves,
};
use crate::{
    i18n::tr,
    nav::ensure_nav,
    recipient::mailbox_key,
    store::{ComposeSender, Message, Store},
    ui::{self, ButtonSize, Icon, Variant, composer::recipient_check_row},
};

fn available(event: &CalendarOccurrence) -> bool {
    event.organizer.is_some() || !event.attendees.is_empty()
}

#[derive(Clone, PartialEq)]
pub(super) enum Request {
    Meeting {
        event: Rc<CalendarOccurrence>,
        purpose: Purpose,
    },
    Revision {
        event: Rc<CalendarOccurrence>,
        review: fluxmail_proto::CalendarMeetingReview,
    },
    Options,
}

fn open(planner: Planner, event: &Rc<CalendarOccurrence>, purpose: Purpose) {
    if !planner.calendar_guard(event.calendar)() {
        return;
    }
    batch(|| {
        planner.put_away();
        planner.reminder.set(None);
        planner.meeting_mail.set(Some(Request::Meeting {
            event: Rc::clone(event),
            purpose,
        }));
    });
}

pub(super) fn offer_button(planner: Planner) -> impl IntoElement {
    ui::sidebar_row(Icon::Clock, tr("calendar.team.options.open"), || false).on_press(move || {
        batch(|| {
            planner.put_away();
            planner.browsing.set(false);
            planner.meeting_mail.set(Some(Request::Options));
        })
    })
}

fn email(planner: Planner, event: &Rc<CalendarOccurrence>) {
    let purpose = if planner.is_over(When::of(event)) {
        Purpose::Notes
    } else {
        Purpose::Prepare
    };
    open(planner, event, purpose);
}

fn local(calendar: &Calendar, event: &CalendarOccurrence) -> bool {
    calendar.kind == CalendarKind::Local
        && !calendar.read_only
        && calendar.enabled
        && event.status != EventStatus::Cancelled
}

fn can_invite(planner: Planner, event: &CalendarOccurrence) -> bool {
    planner
        .calendar(event.calendar)
        .is_some_and(|calendar| local(&calendar, event))
}

pub(super) fn action(planner: Planner, event: &Rc<CalendarOccurrence>) -> Option<impl IntoElement> {
    available(event).then(|| {
        let event = Rc::clone(event);
        ui::sized_icon_label_button(
            Variant::Outline,
            ButtonSize::Md,
            Icon::Mail,
            tr("calendar.team.action"),
        )
        .on_press(move || email(planner, &event))
    })
}

pub(super) fn share_button(planner: Planner, event: &Rc<CalendarOccurrence>) -> impl IntoElement {
    let event = Rc::clone(event);
    ui::card_action(Icon::ForwardMail, "calendar.team.share.action", None)
        .on_press(move || open(planner, &event, Purpose::Share))
}

pub(super) fn invite_button(
    planner: Planner,
    event: &Rc<CalendarOccurrence>,
) -> Option<impl IntoElement> {
    can_invite(planner, event).then(|| {
        let event = Rc::clone(event);
        ui::card_action(Icon::Users, "calendar.team.invite.action", None)
            .on_press(move || open(planner, &event, Purpose::Invite))
    })
}

pub(super) fn invite_item(
    planner: Planner,
    event: &Rc<CalendarOccurrence>,
) -> Option<impl IntoElement> {
    can_invite(planner, event).then(|| {
        let event = Rc::clone(event);
        ui::menu_item(
            Some(Icon::Users),
            tr("calendar.team.invite.action"),
            move || open(planner, &event, Purpose::Invite),
        )
    })
}

pub(super) fn menu_item(
    planner: Planner,
    event: &Rc<CalendarOccurrence>,
) -> Option<impl IntoElement> {
    available(event).then(|| {
        let event = Rc::clone(event);
        ui::menu_item(Some(Icon::Mail), tr("calendar.team.action"), move || {
            email(planner, &event)
        })
    })
}

pub(super) fn share_item(planner: Planner, event: &Rc<CalendarOccurrence>) -> impl IntoElement {
    let event = Rc::clone(event);
    ui::menu_item(
        Some(Icon::ForwardMail),
        tr("calendar.team.share.action"),
        move || open(planner, &event, Purpose::Share),
    )
}

pub(super) fn overlay(planner: Planner) -> impl IntoElement {
    dynamic(move || {
        let request = planner.meeting_mail.get()?;
        Some(untracked(|| match request {
            Request::Meeting { event, purpose } => dialog(planner, event, purpose).into_element(),
            Request::Revision { event, review } => {
                revision::dialog(planner, event, review).into_element()
            }
            Request::Options => options::dialog(planner).into_element(),
        }))
    })
}

/// Imported titles and display names may contain line breaks.
fn clean(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(['\0', '\u{202e}', '\u{202d}'], "")
}

/// Use the displayed occurrence, never its series start or recurrence ID.
fn option_time(slot: &super::editor::free::Slot) -> Option<String> {
    let local = meeting_time(slot.when)?;
    let Some(other) = slot.other_time() else {
        return Some(local);
    };
    Some(nsh_core::t!(
        "calendar.offices.both",
        zone = model::zone_label(&ui::local_zone(), slot.when.start),
        local = local,
        other = other
    ))
}

fn time_note(text: String, compared: bool) -> String {
    if compared {
        format!("{text}\n\n{}", nsh_core::t!("calendar.offices.disclosure"))
    } else {
        text
    }
}

/// A whole day stays on its civil date. A clock change names both offsets.
fn meeting_time(when: When) -> Option<String> {
    if when.all_day {
        let (first, last) = when.days()?;
        return Some(nsh_core::t!(
            "calendar.team.whole_day",
            date = model::days_title(first, last)
        ));
    }
    let zone = ui::local_zone();
    let first = Timestamp::from_second(when.start)
        .ok()?
        .to_zoned_datetime(zone.clone());
    let last = Timestamp::from_second(when.end)
        .ok()?
        .to_zoned_datetime(zone);
    let mut start = ui::wall_time(first.time());
    if first.offset() != last.offset() {
        start = nsh_core::t!(
            "calendar.zone.offset",
            time = start,
            offset = first.strftime("%:z").to_string()
        );
    }
    let start = nsh_core::t!(
        "calendar.zone.date",
        date = model::day_title(first.date()),
        time = start
    );
    let mut end = nsh_core::t!(
        "calendar.zone.offset",
        time = ui::wall_time(last.time()),
        offset = last.strftime("%:z").to_string()
    );
    if first.date() != last.date() {
        end = nsh_core::t!(
            "calendar.zone.date",
            date = model::day_title(last.date()),
            time = end
        );
    }
    Some(nsh_core::t!("calendar.range", start = start, end = end))
}

#[derive(PartialEq)]
struct Review {
    time: String,
    invitation_account: Option<fluxmail_proto::AccountId>,
    confirmed_organizer: Option<fluxmail_proto::IdentityId>,
    senders: Vec<ComposeSender>,
    labels: Vec<String>,
    suggested: Option<usize>,
    roster: people::Roster,
}

const CHANGED: Message = Message::Label("calendar.team.changed");

fn sender_labels(senders: &[ComposeSender], accounts: &[fluxmail_proto::Account]) -> Vec<String> {
    senders
        .iter()
        .map(|sender| {
            let address = sender.address.to_string();
            accounts
                .iter()
                .find(|account| account.id == sender.account)
                .filter(|account| {
                    mailbox_key(account.address.as_str())
                        .is_none_or(|key| Some(key) != mailbox_key(&address))
                })
                .map_or_else(
                    || address.clone(),
                    |account| format!("{address} · {}", account.address),
                )
        })
        .collect()
}

async fn review(store: Store, event: &CalendarOccurrence, invite: bool) -> Result<Review, Message> {
    let calendar = store
        .calendars()
        .await?
        .into_iter()
        .find(|calendar| calendar.id == event.calendar && calendar.enabled)
        .ok_or(CHANGED)?;
    if invite && !local(&calendar, event) {
        return Err(CHANGED);
    }
    let senders = store.compose_senders().await?;
    let accounts = store.accounts();
    let own = accounts
        .iter()
        .filter_map(|account| mailbox_key(account.address.as_str()))
        .chain(
            senders
                .iter()
                .filter_map(|sender| mailbox_key(&sender.address)),
        )
        .collect();
    let roster = people::roster(event, &own);
    let invitation_account = calendar
        .account
        .filter(|_| calendar.kind == CalendarKind::Invitations);
    // An incoming REQUEST can name any of our aliases as ORGANIZER.
    // That alone must not select a sender or unlock an organizer action.
    let claiming = invitation_account.filter(|_| {
        event
            .organizer
            .as_ref()
            .and_then(|who| mailbox_key(&who.address))
            .is_some_and(|key| own.contains(&key))
    });
    let confirmed_organizer = match claiming {
        Some(account) => store.calendar_organizer(account, event).await,
        None => None,
    };
    let suggested = match claiming {
        Some(account) => confirmed_organizer.and_then(|identity| {
            senders
                .iter()
                .position(|from| from.account == account && from.identity == identity)
        }),
        None => people::suggested_sender(&senders, calendar.account, &roster.people),
    };
    let labels = sender_labels(&senders, &accounts);
    let zone = ui::local_zone().iana_name().map(str::to_owned);
    let current = store
        .calendar_events(event.start, event.start.saturating_add(1), zone)
        .await?;
    if !current.contains(event) {
        return Err(CHANGED);
    }
    Ok(Review {
        time: meeting_time(When::of(event)).ok_or(CHANGED)?,
        invitation_account,
        confirmed_organizer,
        roster,
        suggested,
        labels,
        senders,
    })
}

fn dialog(planner: Planner, event: Rc<CalendarOccurrence>, purpose: Purpose) -> impl IntoElement {
    let title = match purpose {
        Purpose::Share => "calendar.team.share.action",
        Purpose::Invite => "calendar.team.invite.action",
        Purpose::Notes | Purpose::Prepare => "calendar.team.action",
    };
    let height = if purpose == Purpose::Share {
        420.0
    } else {
        590.0
    };
    let load = {
        let event = Rc::clone(&event);
        let current = planner.calendar_guard(event.calendar);
        move || {
            let event = Rc::clone(&event);
            async move {
                let data = review(planner.store, &event, purpose == Purpose::Invite).await?;
                current().then(|| Rc::new(data)).ok_or(CHANGED)
            }
        }
    };
    mail_dialog(planner, title, height, load, move |current| {
        (!current.senders.is_empty())
            .then(|| form(planner, Rc::clone(&event), current, purpose).into_element())
    })
}

fn mail_dialog<T: Clone + 'static, F: Future<Output = Result<T, Message>> + 'static>(
    planner: Planner,
    title: &'static str,
    height: f32,
    load: impl Fn() -> F + 'static,
    render: impl Fn(T) -> Option<AnyElement> + 'static,
) -> impl IntoElement {
    // The desktop panel can also overlap the sync notice while offline.
    // Keep its actions in reach. The notice returns when the panel closes.
    planner.store.notifications().defer_sync();
    let close = move || planner.meeting_mail.set(None);
    let source = resource(|| Some(()), move |(), _| load());
    let body = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |style| style.flex_1())
        .style_when(
            || !ui::is_compact(),
            move |style| style.h(move || px((window().height.0 - 48.0).clamp(0.0, height))),
        )
        .child(ui::dialog_header(tr(title), close))
        .child(dynamic(move || {
            if source.loading() {
                return Some(ui::loading_state("mail.loading").into_element());
            }
            if let Some(error) = source.error() {
                return Some(
                    ui::error_state(
                        "calendar.load_failed",
                        error.text(),
                        "common.retry",
                        move || source.refetch(),
                    )
                    .into_element(),
                );
            }
            let current = source.get()?;
            Some(untracked(|| render(current)).unwrap_or_else(|| {
                ui::empty_state("compose.no_sender", "compose.no_sender_hint").into_element()
            }))
        }));
    ui::modal(
        tr(title),
        px(530.0),
        ui::ModalPlacement::Adaptive,
        close,
        body,
    )
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Purpose {
    Prepare,
    Notes,
    Share,
    Invite,
}

impl Purpose {
    fn message(self, title: &str, time: &str) -> (String, String) {
        let (subject, body) = match self {
            Self::Prepare => (
                "calendar.team.prepare_subject",
                "calendar.team.prepare_text",
            ),
            Self::Notes => ("calendar.team.notes_subject", "calendar.team.notes_text"),
            Self::Share => ("calendar.team.share.subject", "calendar.team.share.text"),
            Self::Invite => return (title.to_owned(), String::new()),
        };
        (
            nsh_core::t!(subject, title = title),
            nsh_core::t!(body, title = title, time = time),
        )
    }
}

fn sender_field(
    review: &Rc<Review>,
    sender: Signal<Option<usize>>,
    busy: Signal<bool>,
    invite: bool,
    eligible: Option<&[usize]>,
) -> impl IntoElement {
    let label = if invite {
        "mail.reader.invitation.organizer"
    } else {
        "compose.from"
    };
    sender_menu(&review.labels, sender, busy, label, eligible)
}

fn sender_menu(
    choices: &[String],
    sender: Signal<Option<usize>>,
    busy: Signal<bool>,
    label: &'static str,
    eligible: Option<&[usize]>,
) -> impl IntoElement + use<> {
    let labels = stored(choices.to_vec());
    let shown = move || {
        labels.with(|labels| {
            sender
                .get()
                .and_then(|index| labels.get(index).cloned())
                .unwrap_or_else(|| nsh_core::t!("calendar.team.choose"))
        })
    };
    let items = choices
        .iter()
        .enumerate()
        .filter(|(index, _)| eligible.is_none_or(|list| list.contains(index)))
        .map(|(index, label)| {
            let label = label.clone();
            ui::check_menu_item(
                move || label.clone(),
                move || sender.get() == Some(index),
                move || sender.set(Some(index)),
            )
            .disabled(move || busy.get())
        });
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .justify_between()
        .child(ui::caption(tr(label)))
        .child(
            ui::trailing_menu(ui::menu_button(ButtonSize::Md, shown, move || {
                nsh_core::t!(
                    "calendar.field_value",
                    field = nsh_core::t!(label),
                    value = shown()
                )
            }))
            .children(items),
        )
}

enum FollowUp {
    Proposal(proposal::Proposal),
    CheckIn(checkin::CheckIn),
}

impl FollowUp {
    fn offer(review: &Review, event: &CalendarOccurrence, now: i64) -> Option<Self> {
        proposal::Proposal::offer(review, event, now)
            .map(Self::Proposal)
            .or_else(|| checkin::CheckIn::offer(review, event, now).map(Self::CheckIn))
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Proposal(_) => "calendar.team.proposal.open",
            Self::CheckIn(_) => "calendar.team.checkin.open",
        }
    }

    fn form(
        &self,
        planner: Planner,
        event: Rc<CalendarOccurrence>,
        snapshot: Rc<Review>,
        opened: Signal<bool>,
    ) -> AnyElement {
        match self {
            Self::Proposal(plan) => plan.form(planner, event, snapshot, opened).into_element(),
            Self::CheckIn(plan) => plan.form(planner, event, snapshot, opened).into_element(),
        }
    }
}

fn form(
    planner: Planner,
    event: Rc<CalendarOccurrence>,
    review_data: Rc<Review>,
    initial: Purpose,
) -> impl IntoElement {
    let store = planner.store;
    let nav = ensure_nav();
    let owner = Owner::current();
    let current = planner.calendar_guard(event.calendar);
    let title = moves::titled(&clean(&event.summary));
    let busy = signal(false);
    let error = signal(None::<Message>);
    let location = signal(false);
    let purpose = signal(initial);
    let invite = initial == Purpose::Invite;
    let share = initial == Purpose::Share;
    let mail = !invite && !share;
    let following_up = signal(false);
    let action = ui::now_seconds()
        .filter(|_| mail)
        .and_then(|now| FollowUp::offer(&review_data, &event, now));
    let follow_up_label = action.as_ref().map(FollowUp::label);
    let alternative = action.map(|plan| {
        let snapshot = Rc::clone(&review_data);
        let event = Rc::clone(&event);
        dynamic(move || {
            following_up.get().then(|| {
                untracked(|| {
                    plan.form(
                        planner,
                        Rc::clone(&event),
                        Rc::clone(&snapshot),
                        following_up,
                    )
                })
            })
        })
    });
    let sender = signal(review_data.suggested);
    let defaults = stored(
        review_data
            .roster
            .people
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                (invite && row.suggest_invite() || mail && row.suggested()).then_some(index)
            })
            .collect::<HashSet<_>>(),
    );
    let selected = signal(defaults.with(|initial| initial.clone()));
    let count = move || selected.with(HashSet::len);
    let invalid = review_data.roster.invalid;
    let header = ui::dialog_body()
        .gap_2p5()
        .child(ui::caption(title.clone()))
        .child(ui::note(review_data.time.clone()))
        .child(mail.then(|| {
            ui::choice(
                "calendar.team.purpose",
                vec![
                    ui::option(Purpose::Prepare, "calendar.team.prepare"),
                    ui::option(Purpose::Notes, "calendar.team.notes"),
                ],
                move || purpose.get(),
                move |next| purpose.set(next),
            )
            .disabled(move || busy.get())
            .auto_focus()
        }))
        .child(follow_up_label.map(|label| {
            ui::sized_button(Variant::Outline, ButtonSize::Sm, tr(label))
                .disabled(move || busy.get())
                .on_press(move || following_up.set(true))
        }))
        .child(sender_field(&review_data, sender, busy, invite, None))
        .child((share || invite).then(|| {
            ui::note(tr(if invite {
                "calendar.team.invite.scope"
            } else {
                "calendar.team.share.scope"
            }))
        }))
        .child(
            event
                .location
                .as_deref()
                .filter(|place| (share || invite) && !place.trim().is_empty())
                .map(|place| {
                    view()
                        .gap_1()
                        .child(
                            ui::switch_row(
                                "calendar.team.share.location",
                                None,
                                move || location.get(),
                                move |next| location.set(next),
                            )
                            .disabled(move || busy.get()),
                        )
                        .child(ui::note(place.to_owned()))
                }),
        );
    let rows = if share {
        scroll()
            .flex_1()
            .min_h(px(0.0))
            .child(header)
            .into_element()
    } else {
        let header = header
            .child(mail.then(|| ui::note(tr("calendar.team.scope"))))
            .child((invalid > 0).then(|| {
                ui::note(if invalid == 1 {
                    nsh_core::t!("calendar.team.invalid_one")
                } else {
                    nsh_core::t!("calendar.team.invalid", count = invalid)
                })
            }))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(ui::caption(tr(if invite {
                        "calendar.team.roster.title"
                    } else {
                        "compose.to"
                    })))
                    .child((!review_data.roster.people.is_empty()).then(|| {
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                            nsh_core::t!(if count() == 0 {
                                "calendar.team.reset"
                            } else {
                                "calendar.team.clear"
                            })
                        })
                        .disabled(move || {
                            busy.get() || count() == 0 && defaults.with(|rows| rows.is_empty())
                        })
                        .on_press(move || {
                            if untracked(count) == 0 {
                                selected.set(defaults.with(|rows| rows.clone()));
                            } else {
                                selected.set(HashSet::new());
                            }
                        })
                    })),
            )
            .child(when(
                move || invite && count() == 0,
                || ui::note(tr("calendar.team.invite.empty")),
            ));
        let roster = Rc::clone(&review_data);
        nsh_core::element::list(roster.roster.people.len(), move |at| {
            let list = Rc::clone(&roster);
            let row = computed(move || list.roster.people.get(at.index()).cloned());
            let blocked = move || {
                busy.get() || invite && row.with(|row| row.as_ref().is_none_or(|p| !p.can_invite()))
            };
            view().px_3().child(recipient_check_row(
                move || row.get().map(|p| p.mail.address).unwrap_or_default(),
                move || row.get().map(|p| p.detail(invite)).unwrap_or_default(),
                move || selected.with(|picked| picked.contains(&at.index())),
                blocked,
                move || {
                    if untracked(blocked) {
                        return;
                    }
                    let index = untracked(|| at.index());
                    selected.update(|picked| {
                        if !picked.remove(&index) {
                            picked.insert(index);
                        }
                    });
                },
            ))
        })
        .header(header)
        .estimated_item_size(px(52.0))
        .flex_1()
        .min_h(px(0.0))
        .into_element()
    };
    let disabled =
        move || busy.get() || following_up.get() || sender.get().is_none() || mail && count() == 0;
    let write = move || {
        if untracked(disabled) {
            return;
        }
        let Some(from) = sender
            .get_untracked()
            .and_then(|at| review_data.senders.get(at))
            .cloned()
        else {
            return;
        };
        let picked = selected.get_untracked();
        let (subject, mut text) = purpose.get_untracked().message(&title, &review_data.time);
        let include_location = (share || invite) && location.get_untracked();
        if share
            && include_location
            && let Some(place) = &event.location
        {
            text.push('\n');
            text.push_str(&clean(place));
        }
        let event = Rc::clone(&event);
        let snapshot = Rc::clone(&review_data);
        error.set(None);
        busy.set(true);
        store.run_operation(async move {
            let prepared = async {
                if review(store, &event, invite).await? != *snapshot || !current() {
                    return Err(CHANGED);
                }
                let mut files = Vec::new();
                if share {
                    let zone = ui::local_zone().iana_name().map(str::to_owned);
                    let bytes = store
                        .calendar_share((*event).clone(), zone, include_location)
                        .await?;
                    files.push(NewAttachment {
                        name: nsh_core::t!("calendar.team.share.file"),
                        mime_type: "text/calendar".into(),
                        content_id: None,
                        content: AttachmentContent::Bytes(bytes),
                    });
                }
                Ok(files)
            }
            .await;
            if !owner.is_live() {
                return;
            }
            busy.set(false);
            if !current() || !store.sender_current(&from) {
                error.set(Some(CHANGED));
                return;
            }
            match prepared {
                Ok(files) => batch(|| {
                    planner.meeting_mail.set(None);
                    if invite {
                        let invitation =
                            invitation(&event, &snapshot.roster, &picked, include_location);
                        nav.open_meeting_draft(
                            from,
                            subject,
                            invitation,
                            crate::nav::MeetingSource::Event(event.event, event.instance),
                        );
                    } else {
                        let to = snapshot
                            .roster
                            .people
                            .iter()
                            .enumerate()
                            .filter(|(index, _)| picked.contains(index))
                            .map(|(_, person)| person.mail.clone())
                            .collect();
                        nav.open_work_draft(from, to, subject, text, files);
                    }
                }),
                Err(issue) => error.set(Some(issue)),
            }
        });
    };
    let regular = view()
        .flex_1()
        .min_h(px(0.0))
        .style_when(move || following_up.get(), |style| style.hidden())
        .child(rows)
        .child(dynamic(move || {
            error
                .get()
                .map(|issue| view().px_5().py_2().child(ui::inline_error(issue.text())))
        }))
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    ui::caption(move || {
                        if share {
                            nsh_core::t!("calendar.team.share.file")
                        } else {
                            nsh_core::t!("calendar.team.count", count = count())
                        }
                    })
                    .flex_1(),
                )
                .child(
                    ui::button(Variant::Primary, tr("calendar.team.write"))
                        .disabled(disabled)
                        .busy(move || busy.get())
                        .on_press(write),
                ),
        ));
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(regular)
        .child(alternative)
}

/// The review already resolved this occurrence's local clock. Timed events
/// use the exact instants, all-day events keep their exclusive civil end.
/// Nothing from the original series identifies or updates this new meeting.
fn invitation(
    event: &CalendarOccurrence,
    roster: &people::Roster,
    picked: &HashSet<usize>,
    include_location: bool,
) -> NewInvitation {
    let at = |seconds| EventTime {
        seconds,
        zone: if event.all_day {
            EventZone::Floating
        } else {
            EventZone::Utc
        },
        all_day: event.all_day,
    };
    NewInvitation {
        method: InvitationMethod::Request,
        uid: None,
        sequence: 0,
        // The subject stays editable and is the authoritative title.
        summary: None,
        location: event
            .location
            .as_deref()
            .filter(|_| include_location)
            .map(clean)
            .filter(|text| !text.is_empty()),
        description: None,
        start: at(event.start),
        end: Some(at(event.end)),
        recurrence: None,
        attendees: roster
            .people
            .iter()
            .enumerate()
            .filter(|(index, _)| picked.contains(index))
            .filter_map(|(_, person)| person.guest())
            .collect(),
    }
}
