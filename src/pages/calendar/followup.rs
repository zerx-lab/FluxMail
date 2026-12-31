//! The follow-up belongs to the linked message. A recurring occurrence
//! can have its own invitation, or share the original mail with others.

use std::rc::Rc;

use fluxmail_proto::{CalendarKind, CalendarOccurrence, MailboxRole, MessageSummary};
use nsh_core::prelude::*;

use super::{Planner, model, model::When};
use crate::{
    i18n::tr,
    nav::ensure_nav,
    pages::records::{Kind, Records},
    store::{Message, Store},
    ui::{self, Icon},
};

const ACTION: &str = "calendar.team.followup.action";
const CHANGED: Message = Message::Label("calendar.team.followup.changed");

pub(super) fn button(planner: Planner, event: &Rc<CalendarOccurrence>) -> Option<impl IntoElement> {
    let open = action(planner, event, true)?;
    Some(ui::card_action(Icon::CheckCircle, ACTION, None).on_press(open))
}

pub(super) fn item(
    planner: Planner,
    event: &Rc<CalendarOccurrence>,
) -> Option<nsh_base::MenuItemElement> {
    let open = action(planner, event, false)?;
    Some(ui::menu_item(Some(Icon::CheckCircle), tr(ACTION), open))
}

fn action(
    planner: Planner,
    event: &Rc<CalendarOccurrence>,
    card: bool,
) -> Option<impl Fn() + 'static> {
    event.message?;
    let event = Rc::clone(event);
    let key = model::key(&event);
    let records = Records::ensure();
    let nav = ensure_nav();
    let store = planner.store;
    let same_calendar = planner.calendar_guard(event.calendar);
    Some(move || {
        let event = Rc::clone(&event);
        // A reminder's dialog shows the card's facts too. It covers the
        // calendar, so it is what must stay instead of an open card.
        let reminder = planner
            .reminder
            .get_untracked()
            .filter(|reminder| Rc::ptr_eq(&reminder.item, &event));
        let read = planner.mailboxes.get_untracked();
        let request = planner.opening.get_untracked().wrapping_add(1);
        planner.opening.set(request);
        let current = move || {
            planner.opening.try_get() == Some(request)
                && same_calendar()
                && untracked(|| match &reminder {
                    Some(held) => {
                        // Its own dialog is the only one.
                        planner.uncovered(nav)
                            && planner.store.notifications().open_dialogs() == 1
                            && planner.reminder.with(|open| {
                                open.as_ref().is_some_and(|open| Rc::ptr_eq(open, held))
                            })
                    }
                    None => planner.in_front(nav) && (!card || planner.peeks.shows(key)),
                })
        };
        store.run_operation(async move {
            let checked = async {
                let first = source(store, &event).await?;
                if !read.current(store, Some(first.account)) {
                    return Err(CHANGED);
                }
                if !event.recurring {
                    return Ok(Some(first));
                }
                if !current() || !confirm(&event, &first).await? || !current() {
                    return Ok(None);
                }
                // A detached update can change the source for one date
                // while the choice is open. Never switch records silently.
                let latest = source(store, &event).await?;
                if !read.current(store, Some(latest.account))
                    || first.account != latest.account
                    || first.from != latest.from
                    || first.subject != latest.subject
                    || first.date != latest.date
                {
                    return Err(CHANGED);
                }
                Ok(Some(latest))
            }
            .await;
            if !current() {
                return;
            }
            match checked {
                Ok(Some(message)) => batch(|| {
                    planner.put_away();
                    planner.reminder.set(None);
                    // Records reads the original snapshot, including any
                    // other notes, and checks it again when the user saves.
                    records.open(Kind::Task, &message);
                }),
                Ok(None) => {}
                Err(error) => store.report("calendar.team.followup.failed", error),
            }
        });
    })
}

async fn source(store: Store, event: &CalendarOccurrence) -> Result<MessageSummary, Message> {
    let id = event.message.ok_or(CHANGED)?;
    let calendar = store
        .calendars()
        .await?
        .into_iter()
        .find(|calendar| calendar.enabled && calendar.id == event.calendar)
        .ok_or(CHANGED)?;
    let message = store.message_summary(id).await.map_err(|error| {
        if error == Message::NotFound {
            CHANGED
        } else {
            error
        }
    })?;
    let linked = match calendar.kind {
        CalendarKind::Invitations => calendar.account == Some(message.account),
        CalendarKind::Local => calendar.account.is_none(),
    };
    if !linked
        || message.id != id
        || message.flags.draft
        || !store.mailboxes().iter().any(|folder| {
            folder.id == message.mailbox
                && folder.account == message.account
                && folder.role != MailboxRole::Drafts
        })
    {
        return Err(CHANGED);
    }
    let zone = ui::local_zone().iana_name().map(str::to_owned);
    let current = store
        .calendar_events(event.start, event.start.saturating_add(1), zone)
        .await?;
    if !current.contains(event) {
        return Err(CHANGED);
    }
    Ok(message)
}

async fn confirm(event: &CalendarOccurrence, message: &MessageSummary) -> Result<bool, Message> {
    let line = |value: &str| value.split_whitespace().collect::<Vec<_>>().join(" ");
    let subject = if message.subject.trim().is_empty() {
        nsh_core::t!("mail.no_subject")
    } else {
        line(&message.subject)
    };
    let from = message
        .from
        .as_ref()
        .map(|who| line(&who.address))
        .filter(|address| !address.is_empty())
        .unwrap_or_else(|| nsh_core::t!("mail.reader.unknown_sender"));
    let when = When::of(event);
    ui::confirm_text(
        nsh_core::t!("calendar.team.followup.shared"),
        nsh_core::t!(
            "calendar.team.followup.scope",
            date = when.date_text(),
            hours = when.hours_text(),
            subject = subject,
            from = from
        ),
        "calendar.team.followup.open",
    )
    .await
}
