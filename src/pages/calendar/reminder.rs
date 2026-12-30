//! A notification can start the app, arrive over a draft, or point to a
//! changed instance. Resolve it only when the window can show the answer.

use std::rc::Rc;

use fluxmail_proto::CalendarOccurrence;
use nsh_core::prelude::*;

use super::{Planner, editor, model::When, moves, peek};
use crate::{
    i18n::tr,
    nav::ensure_nav,
    store::{CalendarScope, Load, Message},
    ui::{self, ButtonSize, ModalPlacement, Variant},
};

#[derive(PartialEq)]
pub(super) struct Reminder {
    token: String,
    pub(super) item: Rc<CalendarOccurrence>,
    own: bool,
}

pub(super) fn overlay(planner: Planner) -> impl IntoElement {
    let nav = ensure_nav();
    let store = planner.store;
    let requests = stored(0_u64);
    let pending = stored(None::<(String, CalendarScope)>);
    effect(move || {
        let request = requests.with(|serial| {
            *serial = serial.wrapping_add(1);
            *serial
        });
        let Some(token) = nav.pending_calendar_reminder() else {
            pending.replace(None);
            return;
        };
        // Keep the first source while a form is blocking the window or a
        // revision restarts the lookup. A switch back cannot renew consent.
        let read = pending.with(|held| {
            if let Some((prior, scope)) = held
                && *prior == token
            {
                return scope.clone();
            }
            let scope = planner.mailboxes.get_untracked();
            *held = Some((token.clone(), scope.clone()));
            scope
        });
        if store.load() != Load::Ready
            || planner.editing()
            || store.notifications().open_dialogs() > 0
        {
            return;
        }
        let _ = store.calendar_revision();
        store.run_operation(async move {
            let loaded = async {
                let calendars = store.calendars().await?;
                let item = store
                    .calendar_reminder_target(token.clone())
                    .await?
                    .ok_or(Message::Label("calendar.alert.expired"))?;
                let calendar = calendars
                    .iter()
                    .find(|calendar| calendar.id == item.calendar && calendar.enabled)
                    .ok_or(Message::Label("calendar.alert.expired"))?;
                if !read.current(store, calendar.account) {
                    return Err(Message::Label("calendar.alert.expired"));
                }
                let own = !calendar.read_only;
                let account = calendar.account;
                let (date, _) = When::of(&item)
                    .days()
                    .ok_or(Message::Label("calendar.alert.expired"))?;
                Ok::<_, Message>((calendars, item, own, account, date))
            }
            .await;
            if requests.try_with(|serial| *serial) != Some(request)
                || !nav.take_calendar_reminder(&token)
            {
                return;
            }
            match loaded {
                Ok((mut calendars, item, own, account, date)) => nav.show_calendar(move || {
                    if nav.pending_calendar_reminder().is_some() || planner.editing() {
                        return;
                    }
                    if !read.current(store, account) {
                        store.notifications().dismiss_calendar(&token);
                        return;
                    }
                    let now = planner.mailboxes.get_untracked();
                    calendars.retain(|c| read.unchanged(&now, c.account));
                    batch(|| {
                        store.notifications().dismiss_calendar(&token);
                        planner.show_calendars(calendars);
                        planner.go_to(date);
                        planner.reminder.set(Some(Rc::new(Reminder {
                            token,
                            item: Rc::new(item),
                            own,
                        })));
                    });
                }),
                Err(error) => {
                    store.notifications().dismiss_calendar(&token);
                    store.report("calendar.open_failed", error);
                }
            }
        });
    });
    dynamic(move || {
        let reminder = planner.reminder.get()?;
        Some(untracked(|| details(planner, &reminder).into_element()))
    })
}

/// Reuse the event card, including its join link. A read-only invitation
/// without its original message is still a useful destination.
fn details(planner: Planner, reminder: &Reminder) -> impl IntoElement {
    let close = move || planner.reminder.set(None);
    let item = &reminder.item;
    let title = moves::titled(&item.summary);
    let heading = title.clone();
    let when = When::of(item);
    let end = when.instants().map(|(_, end)| end);
    let action = {
        let item = Rc::clone(item);
        let label = if reminder.own {
            "calendar.edit_event"
        } else if item.message.is_some() {
            "calendar.open_mail"
        } else {
            "calendar.reuse.action"
        };
        let own = reminder.own;
        ui::sized_button(Variant::Outline, ButtonSize::Sm, tr(label)).on_press(move || {
            close();
            if own {
                planner.open(Rc::clone(&item));
            } else if let Some(message) = item.message {
                moves::open_mail(planner, message, &item);
            } else {
                editor::reuse::open(planner, &item);
            }
        })
    };
    let body = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |style| style.flex_1())
        .style_when(
            || !ui::is_compact(),
            |style| style.max_h(move || px((window().height.0 - 48.0).max(0.0))),
        )
        .child(ui::dialog_header(move || heading.clone(), close))
        .child(
            scroll()
                .min_h(px(0.0))
                .flex_shrink(1.0)
                .style_when(ui::is_compact, |style| style.flex_1())
                .child(ui::dialog_body().child(peek::facts(planner, item, when, reminder.own))),
        )
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap_2()
                .child(ui::calendar_delay(reminder.token.clone(), end, close))
                .child(action),
        ));
    ui::modal(
        move || title.clone(),
        ui::DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        close,
        body,
    )
}
