//! Match by the original occurrence, including moved shifts. Keep only
//! indexes in the pager so even a large file formats one page at a time.
use super::{Icon, Review, range, roster, stamp, ui};
use fluxmail_proto::{EventOverride, EventTime, EventZone, ScheduleChange};
use nsh_core::prelude::*;
use std::{collections::BTreeMap, rc::Rc};

const PER_PAGE: usize = 4;

#[derive(Clone, Copy)]
enum Change {
    Restored(usize),
    Skipped(usize),
    Exception(Option<usize>, Option<usize>),
}

fn differences<T: PartialEq>(
    before: &[T],
    after: &[T],
    date: fn(&T) -> &EventTime,
) -> impl Iterator<Item = (Option<usize>, Option<usize>)> {
    let key = |item: &T| {
        let at = date(item);
        (
            at.seconds,
            at.all_day,
            !at.all_day && at.zone == EventZone::Floating,
        )
    };
    let mut index = BTreeMap::<_, (Option<usize>, Option<usize>)>::new();
    for (i, item) in before.iter().enumerate() {
        index.entry(key(item)).or_default().0 = Some(i);
    }
    for (i, item) in after.iter().enumerate() {
        index.entry(key(item)).or_default().1 = Some(i);
    }
    index
        .into_values()
        .filter(move |(old, new)| old.and_then(|i| before.get(i)) != new.and_then(|i| after.get(i)))
}

fn changes(row: &ScheduleChange) -> Vec<Change> {
    let old = row.previous.as_deref();
    let excluded = old
        .map(|event| event.exdates.as_slice())
        .unwrap_or_default();
    let exceptions = old
        .map(|event| event.overrides.as_slice())
        .unwrap_or_default();
    differences(excluded, &row.incoming.exdates, |date| date)
        .filter_map(|pair| match pair {
            (Some(i), None) => Some(Change::Restored(i)),
            (None, Some(i)) => Some(Change::Skipped(i)),
            _ => None,
        })
        .chain(
            differences(exceptions, &row.incoming.overrides, |item| {
                &item.recurrence_id
            })
            .map(|(old, new)| Change::Exception(old, new)),
        )
        .collect()
}

fn has_roster(change: &EventOverride) -> bool {
    change.replace_attendees || !change.attendees.is_empty()
}

fn exception(change: Option<&EventOverride>, compare_people: bool) -> String {
    let Some(item) = change else {
        return nsh_core::t!("calendar.schedule.regular");
    };
    if item.cancelled {
        return nsh_core::t!("calendar.schedule.cancelled");
    }
    let start = item.start.as_ref().unwrap_or(&item.recurrence_id);
    let mut lines = vec![match &item.end {
        Some(end) => range(start, end),
        None => stamp(start).unwrap_or_default(),
    }];
    for (field, value) in [
        ("calendar.field.title", &item.summary),
        ("mail.reader.invitation.location", &item.location),
        ("calendar.field.description", &item.description),
    ] {
        if let Some(value) = value {
            let value = if value.is_empty() {
                nsh_core::t!("calendar.schedule.cleared")
            } else {
                value.clone()
            };
            lines.push(nsh_core::t!(
                "calendar.field_value",
                field = nsh_core::t!(field),
                value = value
            ));
        }
    }
    if let Some(free) = item.transparent {
        lines.push(nsh_core::t!(if free {
            "calendar.available.badge"
        } else {
            "calendar.schedule.busy"
        }));
    }
    if compare_people {
        lines.push(nsh_core::t!(if item.replace_attendees {
            "calendar.schedule.full_list"
        } else if item.attendees.is_empty() {
            "calendar.schedule.same_list"
        } else {
            "calendar.schedule.list_changes"
        }));
        if !item.attendees.is_empty() {
            lines.push(roster(&item.attendees));
        } else if item.replace_attendees {
            lines.push(nsh_core::t!("calendar.schedule.cleared"));
        }
    }
    lines.join("\n").replace(['\u{202e}', '\u{202d}'], "")
}

fn detail(row: &ScheduleChange, change: Change) -> Option<String> {
    let previous = row.previous.as_deref();
    Some(match change {
        Change::Restored(i) => nsh_core::t!(
            "calendar.schedule.restored",
            date = stamp(previous?.exdates.get(i)?)?
        ),
        Change::Skipped(i) => nsh_core::t!(
            "calendar.schedule.skipped",
            date = stamp(row.incoming.exdates.get(i)?)?
        ),
        Change::Exception(before, after) => {
            let old = before.and_then(|i| previous?.overrides.get(i));
            let new = after.and_then(|i| row.incoming.overrides.get(i));
            let compare_people = old.is_some_and(has_roster) || new.is_some_and(has_roster);
            let date = stamp(&new.or(old)?.recurrence_id)?;
            let mut lines = vec![nsh_core::t!("calendar.schedule.instance", date = date)];
            if previous.is_some() {
                lines.push(nsh_core::t!(
                    "calendar.schedule.old_shift",
                    details = exception(old, compare_people)
                ));
            }
            lines.push(nsh_core::t!(
                "calendar.schedule.new_shift",
                details = exception(new, compare_people)
            ));
            lines.join("\n")
        }
    })
}

pub(super) fn review(plan: &Rc<Review>, position: usize, busy: Signal<bool>) -> Option<AnyElement> {
    let changes = changes(plan.plan.entries.get(position)?);
    if changes.is_empty() {
        return None;
    }
    let pages = changes.len().div_ceil(PER_PAGE);
    let page = signal(0_usize);
    let plan = Rc::clone(plan);
    Some(
        view()
            .gap_2()
            .child((pages > 1).then(|| {
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        ui::icon_button(Icon::ChevronLeft, "calendar.schedule.earlier")
                            .disabled(move || busy.get() || page.get() == 0)
                            .on_press(move || page.update(|n| *n = n.saturating_sub(1))),
                    )
                    .child(ui::caption(move || {
                        nsh_core::t!(
                            "calendar.schedule.pages",
                            page = page.get() + 1,
                            pages = pages
                        )
                    }))
                    .child(
                        ui::icon_button(Icon::ChevronRight, "calendar.schedule.later")
                            .disabled(move || busy.get() || page.get() + 1 >= pages)
                            .on_press(move || page.update(|n| *n = (*n + 1).min(pages - 1))),
                    )
            }))
            .child(dynamic(move || {
                let row = plan.plan.entries.get(position)?;
                Some(
                    view().gap_2().children(
                        changes
                            .iter()
                            .skip(page.get() * PER_PAGE)
                            .take(PER_PAGE)
                            .filter_map(|&change| detail(row, change))
                            .map(ui::note),
                    ),
                )
            }))
            .child(ui::row_divider())
            .into_element(),
    )
}
