//! Acting on events without their form: moving one where it was dropped,
//! deleting one, answering an invitation. Moves and deletions happen at once
//! and offer to take themselves back.

use std::{rc::Rc, time::Duration};

use fluxmail_proto::{
    CALENDAR_UNDO_SECONDS, CalendarEvent, CalendarOccurrence, CalendarReplyScope,
    InvitationResponse, MessageId, ParticipantRole, ParticipationStatus,
};
use nsh_core::prelude::timer;

use super::{
    Planner,
    editor::{self, Scope},
    model::{Entry, When},
};
use crate::{
    nav::ensure_nav,
    store::{Message, Store},
    ui,
};

/// The answers an invitation takes, and what each is called.
pub(super) const ANSWERS: [(InvitationResponse, &str); 3] = [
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
];

pub(super) fn role_key(role: ParticipantRole) -> &'static str {
    match role {
        ParticipantRole::Required => "calendar.team.roster.required",
        ParticipantRole::Optional => "calendar.team.roster.optional",
        ParticipantRole::Chair => "calendar.team.roster.chair",
        ParticipantRole::NonParticipant => "calendar.team.observer",
    }
}

/// What an attendee's answer is called.
pub(super) fn status_key(status: ParticipationStatus) -> &'static str {
    match status {
        ParticipationStatus::NeedsAction => "calendar.status.pending",
        ParticipationStatus::Accepted => "mail.reader.invitation.accepted",
        ParticipationStatus::Declined => "mail.reader.invitation.declined",
        ParticipationStatus::Tentative => "mail.reader.invitation.tentatively_accepted",
        ParticipationStatus::Delegated => "calendar.status.delegated",
    }
}

/// Keep the meeting visible when the person chose an answer: its time or
/// invitation may change while the scope question is open.
pub(super) async fn answer(
    planner: Planner,
    occurrence: Rc<CalendarOccurrence>,
    response: InvitationResponse,
    current: impl Fn() -> bool,
) {
    if current()
        && let Err(error) = answer_selected(planner, &occurrence, response, &current).await
        && current()
    {
        planner
            .store
            .report("mail.reader.invitation.reply_failed", error);
    }
}

async fn answer_selected(
    planner: Planner,
    occurrence: &CalendarOccurrence,
    response: InvitationResponse,
    current: impl Fn() -> bool,
) -> Result<(), Message> {
    let store = planner.store;
    let zone = ui::local_zone().iana_name().map(str::to_owned);
    let mut scope = CalendarReplyScope::Occurrence;
    if occurrence.recurring {
        let event = store
            .calendar_event(occurrence.event)
            .await?
            .filter(|event| event.uid == occurrence.uid && event.calendar == occurrence.calendar)
            .ok_or(Message::Label("calendar.reply.changed"))?;
        if !current() {
            return Ok(());
        }
        // A separately invited week can arrive without the series.
        if let Some(message) = event.message.filter(|_| event.recurrence.is_some()) {
            let name = titled(&occurrence.summary);
            let title = match response {
                InvitationResponse::Accepted => nsh_core::t!("calendar.reply.accept", name = name),
                InvitationResponse::Tentative => {
                    nsh_core::t!("calendar.reply.tentative", name = name)
                }
                InvitationResponse::Declined => nsh_core::t!("calendar.reply.decline", name = name),
            };
            let when = When::of(occurrence);
            let shown = [when.date_text(), when.hours_text()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            let choice = ui::choose_text(
                title,
                nsh_core::t!("calendar.reply.hint", when = shown),
                [
                    ("one", "calendar.reply.one"),
                    ("all", "calendar.reply.series"),
                ],
            )
            .await?;
            scope = match choice.as_deref() {
                Some("one") => CalendarReplyScope::Occurrence,
                Some("all") => CalendarReplyScope::Series { message },
                _ => return Ok(()),
            };
        }
    }
    if !current() {
        return Ok(());
    }
    let original = store
        .respond_to_calendar_invitation(occurrence.clone(), zone, scope, response)
        .await?;
    if !current() {
        return Ok(());
    }
    if let Some(original) = original {
        if ui::confirm_text(
            nsh_core::t!("calendar.reply.unsupported"),
            nsh_core::t!("calendar.reply.original_hint"),
            "calendar.reply.open_original",
        )
        .await?
            && current()
        {
            open_mail(planner, original, occurrence);
        }
        return Ok(());
    }
    if occurrence.recurring {
        store.notifications().done(match scope {
            CalendarReplyScope::Occurrence => nsh_core::t!("calendar.reply.queued_one"),
            CalendarReplyScope::Series { .. } => nsh_core::t!("calendar.reply.queued_series"),
        });
    }
    Ok(())
}

/// Opens the mail an event is from.
pub(super) fn open_mail(planner: Planner, message: MessageId, occurrence: &CalendarOccurrence) {
    planner.put_away();
    ensure_nav().open_reader(message, titled(&occurrence.summary).into());
}

/// What was dragged was let go: an event goes there, free room becomes the
/// new event that `create` makes of it.
pub(super) fn land(planner: Planner, create: impl FnOnce(When)) {
    let Some((hold, when)) = planner.drags.drop() else {
        return;
    };
    match hold.entry() {
        Some(entry) => reschedule(planner, Rc::clone(entry), when),
        None => {
            planner.drags.settle();
            if !(planner.spent() && hold.slid(when)) {
                create(when);
            }
        }
    }
}

/// Moves `entry` to `when`. One of a series asks whether the others go with
/// it.
fn reschedule(planner: Planner, entry: Rc<Entry>, when: When) {
    let store = planner.store;
    if entry.when() == when {
        planner.drags.settle();
        return;
    }
    store.run_operation(async move {
        match change(store, &entry, when).await {
            // The calendar shows it at its new place as it loads again.
            Ok(Some((event, scope))) => {
                let key = if scope == Scope::Occurrence && event.recurrence.is_some() {
                    "calendar.moved_one"
                } else {
                    "calendar.moved"
                };
                let mut place = when.date_text();
                let hours = when.hours_text();
                if !hours.is_empty() {
                    place = format!("{place}, {hours}");
                }
                let text = nsh_core::t!(key, name = titled(&entry.event.summary), place = place);
                offer_back(planner, text, event, false);
            }
            Ok(None) => planner.drags.settle(),
            Err(error) => {
                planner.drags.settle();
                store.report("calendar.save_failed", error);
            }
        }
    });
}

/// The event as it was before the move, and what moved; `None` when the
/// person called it off.
async fn change(
    store: Store,
    entry: &Entry,
    when: When,
) -> Result<Option<(CalendarEvent, Scope)>, Message> {
    let read = async || {
        store
            .calendar_event(entry.event.event)
            .await?
            .ok_or(Message::Label("calendar.event_gone"))
    };
    let mut event = read().await?;
    let scope = if event.recurrence.is_none() {
        Scope::Series
    } else if editor::moves_alone(&event, &entry.event, when) {
        Scope::Occurrence
    } else {
        let chosen = ui::choose_text(
            nsh_core::t!("calendar.move_title", name = titled(&event.summary)),
            nsh_core::t!("calendar.move_hint"),
            [
                ("one", "calendar.scope.occurrence"),
                ("all", "calendar.scope.series"),
            ],
        )
        .await?;
        let scope = match chosen.as_deref() {
            Some("one") => Scope::Occurrence,
            Some("all") => Scope::Series,
            _ => return Ok(None),
        };
        // A sync or an answer may have changed it while the question stood.
        event = read().await?;
        scope
    };
    // What was pressed is as old as the calendar's last load: one instance is
    // saved from what it holds now. A whole series moves as far as it was
    // dragged from where it was pressed.
    let occurrence = if scope == Scope::Occurrence && event.recurrence.is_some() {
        Rc::new(editor::instance_now(store, &event, &entry.event).await?)
    } else {
        Rc::clone(&entry.event)
    };
    let draft = editor::moved(&event, &occurrence, when, scope).map_err(Message::Label)?;
    store.save_calendar_event(draft).await?;
    Ok(Some((event, scope)))
}

/// Deletes the event of `occurrence`, `scope` of it.
pub(super) fn delete(planner: Planner, occurrence: Rc<CalendarOccurrence>, scope: Scope) {
    let store = planner.store;
    planner.put_away();
    store.run_operation(async move {
        match store.calendar_event(occurrence.event).await {
            Ok(Some(event)) => remove(planner, event, &occurrence, scope),
            Ok(None) => {}
            Err(error) => store.report("calendar.delete_failed", error),
        }
    });
}

/// Deletes `occurrence` of `event` alone, or the event with every instance.
fn remove(planner: Planner, event: CalendarEvent, occurrence: &CalendarOccurrence, scope: Scope) {
    let store = planner.store;
    let instance = (scope == Scope::Occurrence && event.recurrence.is_some())
        .then(|| editor::occurrence_instance(&event, occurrence));
    let text = nsh_core::t!(
        if instance.is_some() {
            "calendar.deleted_one"
        } else {
            "calendar.deleted"
        },
        name = titled(&occurrence.summary)
    );
    store.run_operation(async move {
        let whole = instance.is_none();
        match store.delete_calendar_event(event.id, instance).await {
            Ok(()) => offer_back(planner, text, event, whole),
            Err(error) => store.report("calendar.delete_failed", error),
        }
    });
}

/// Deletes the event of `occurrence`, which follows mail, once the person
/// agreed: only the mail can bring it back.
pub(super) fn discard(planner: Planner, occurrence: Rc<CalendarOccurrence>) {
    let store = planner.store;
    let current = planner.calendar_guard(occurrence.calendar);
    planner.put_away();
    store.run_operation(async move {
        if let Err(error) = discard_agreed(store, &occurrence, current).await
            && current()
        {
            store.report("calendar.delete_failed", error);
        }
    });
}

async fn discard_agreed(
    store: Store,
    occurrence: &CalendarOccurrence,
    current: impl Fn() -> bool,
) -> Result<(), Message> {
    let Some(event) = store.calendar_event(occurrence.event).await? else {
        return Ok(());
    };
    if !current() || event.calendar != occurrence.calendar || event.uid != occurrence.uid {
        return Ok(());
    }
    let series = event.recurrence.is_some();
    let agreed = ui::confirm_destructive(
        nsh_core::t!(
            "calendar.delete_invitation_title",
            name = titled(&occurrence.summary)
        ),
        if series {
            "calendar.delete_invitation_series_hint"
        } else {
            "calendar.delete_invitation_hint"
        },
        "calendar.delete",
    )
    .await?;
    if !agreed || !current() {
        return Ok(());
    }
    // Without its series, a single instance is an event of its own.
    let instance = (!series).then(|| editor::occurrence_instance(&event, occurrence));
    store.delete_calendar_event(event.id, instance).await
}

/// Says what was done (`text`) with an Undo that brings `event` back as it
/// was; `gone` once the event itself is deleted.
fn offer_back(planner: Planner, text: String, event: CalendarEvent, gone: bool) {
    let store = planner.store;
    let id = event.id;
    let calendar = event.calendar;
    let draft = (!gone).then(|| editor::restored(&event));
    let uid = event.uid;
    let notifications = store.notifications();
    notifications.offer_undo(text, move || {
        let draft = draft.clone();
        let uid = uid.clone();
        store.run_operation(async move {
            let saved = match draft {
                Some(draft) => store.save_calendar_event(draft).await,
                None => store.undo_calendar_deletion(calendar, id, uid).await,
            };
            if let Err(error) = saved {
                store.report("calendar.save_failed", error);
            }
        });
    });
    let offer = notifications.latest_offer().map(|offer| (id, offer));
    if gone && let Some((_, key)) = offer {
        // Hovering or opening a dialog can pause a normal toast. Never
        // offer to bring an event back once its deletion snapshot expires.
        store.run_operation(async move {
            timer(Duration::from_secs(u64::from(CALENDAR_UNDO_SECONDS))).await;
            notifications.consume_offer(key);
        });
    }
    let _ = planner.undoes.try_with(|undoes| *undoes = offer);
}

/// What an event is called: `summary`, or that it has no title.
pub(super) fn titled(summary: &str) -> String {
    if summary.trim().is_empty() {
        nsh_core::t!("calendar.untitled")
    } else {
        summary.to_owned()
    }
}
