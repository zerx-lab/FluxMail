//! Look only at the writer's visible calendars. Do not disclose titles or
//! notes of an overlapping event in the confirmation or the outgoing message.

use std::time::Duration;

use crate::nav::MeetingSource;
use fluxmail_proto::{CalendarOccurrence, EventTime};
use jiff::tz::TimeZone;
use nsh_core::prelude::*;

use super::{Store, time, ui};
use crate::store::{Message, calendar_addresses, calendar_answer};

const DAY: i64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Interval {
    start: i64,
    end: i64,
}

impl Interval {
    fn new(start: i64, end: i64, all_day: bool, zone: &TimeZone) -> Option<Self> {
        let local = |seconds| {
            if all_day {
                time::local_midnight(seconds, zone.clone())
            } else {
                Some(seconds)
            }
        };
        let (start, end) = (local(start)?, local(end)?);
        (start < end).then_some(Self { start, end })
    }

    fn touches(self, other: Self) -> bool {
        self.start < other.end && self.end > other.start
    }
}

#[derive(Clone, PartialEq)]
struct Window {
    interval: Interval,
    zone: TimeZone,
    revision: u64,
    source: Option<MeetingSource>,
}

impl Window {
    fn new(
        store: Store,
        source: Option<MeetingSource>,
        start: &EventTime,
        end: &EventTime,
    ) -> Option<Self> {
        let zone = ui::local_zone();
        Some(Self {
            interval: Interval::new(start.seconds, end.seconds, start.all_day, &zone)?,
            zone,
            revision: store.calendar_revision(),
            source,
        })
    }

    fn overlaps(&self, event: &CalendarOccurrence) -> bool {
        // Only the actual occurrence that opened this composer is the
        // same appointment. Another instance of that series still matters.
        self.source != Some(MeetingSource::Event(event.event, event.instance))
            && Interval::new(event.start, event.end, event.all_day, &self.zone)
                .is_some_and(|other| self.interval.touches(other))
    }

    async fn lookup(&self, store: Store) -> Result<Check, Message> {
        let calendars = store.calendars().await?;
        if !calendars.iter().any(|c| c.enabled) {
            return Ok(Check::Hidden);
        }
        let rows = store
            .calendar_events(
                self.interval.start.saturating_sub(DAY),
                self.interval.end.saturating_add(DAY),
                self.zone.iana_name().map(str::to_owned),
            )
            .await?;
        let addresses = if rows
            .iter()
            .any(|event| event.organizer.is_some() && self.overlaps(event))
        {
            calendar_addresses(store.accounts(), store.identities().await?)
        } else {
            Vec::new()
        };
        let mut count = rows
            .iter()
            .filter(|event| {
                self.overlaps(event)
                    && event.blocks_time(calendar_answer(event, &calendars, &addresses))
            })
            .count();
        let holds = store.calendar_holds().await?;
        let now = ui::now_seconds().ok_or(Message::Label("office.meeting.unchecked"))?;
        let mut next_expiry: Option<i64> = None;
        for hold in holds {
            if hold.expires > now
                && self.source != Some(MeetingSource::Hold(hold.id))
                && hold
                    .slots
                    .iter()
                    .any(|slot| slot.overlaps(self.interval.start, self.interval.end))
            {
                count += 1;
                next_expiry = Some(next_expiry.map_or(hold.expires, |at| at.min(hold.expires)));
            }
        }
        Ok(if self.revision != store.calendar_revision() {
            Check::Unknown
        } else if count == 0 {
            Check::Clear
        } else {
            Check::Overlap { count, next_expiry }
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Check {
    Hidden,
    Unknown,
    Clear,
    Overlap {
        count: usize,
        next_expiry: Option<i64>,
    },
}

impl Check {
    fn text(self) -> String {
        match self {
            Self::Hidden => nsh_core::t!("office.meeting.hidden"),
            Self::Unknown => nsh_core::t!("office.meeting.unchecked"),
            Self::Clear => nsh_core::t!("office.meeting.checked"),
            Self::Overlap { count, .. } => nsh_core::t!("office.meeting.busy", count = count),
        }
    }
}

pub(super) fn notice(
    store: Store,
    source: Option<MeetingSource>,
    start: Signal<Option<i64>>,
    end: Signal<Option<i64>>,
    all_day: Signal<bool>,
) -> impl IntoElement {
    let query = computed(move || {
        let (start, end) =
            time::event_times(start.get()?, end.get()?, all_day.get(), ui::local_zone())?;
        Window::new(store, source, &start, &end)
    });
    let found = resource(
        move || query.get(),
        move |window, _| async move {
            let answer = window.lookup(store).await?;
            Ok::<_, Message>((window, answer))
        },
    );
    dynamic(move || {
        let window = query.get()?;
        if found.loading() {
            return Some(ui::note(crate::i18n::tr("office.meeting.checking")).into_element());
        }
        let check = if found.error().is_some() {
            Check::Unknown
        } else {
            let (loaded, answer) = found.get()?;
            if loaded != window {
                return None;
            }
            answer
        };
        // Expiry does not publish a calendar edit. Only arm a timer for
        // holds that actually affect this window. Its owner goes away on
        // a time change, a new result or dismissal of the meeting editor.
        if let Check::Overlap {
            next_expiry: Some(at),
            ..
        } = check
            && let Some(now) = ui::now(TimeZone::UTC)
        {
            let millis = at
                .saturating_mul(1000)
                .saturating_sub(now.timestamp().as_millisecond());
            let delay = Duration::from_millis(u64::try_from(millis).unwrap_or_default());
            set_timeout(delay, move || found.refetch());
        }
        Some(match check {
            Check::Overlap { .. } => ui::caution(move || check.text()).into_element(),
            _ => ui::note(move || check.text()).into_element(),
        })
    })
}

/// A draft may have stayed open overnight. Re-read at the actual send
/// review, even if the details panel has never been opened on this device.
pub(super) async fn warning(
    store: Store,
    source: Option<MeetingSource>,
    invitation: &fluxmail_proto::NewInvitation,
) -> Option<String> {
    let window = Window::new(store, source, &invitation.start, invitation.end.as_ref()?)?;
    match window.lookup(store).await.unwrap_or(Check::Unknown) {
        check @ (Check::Overlap { .. } | Check::Unknown) => Some(check.text()),
        Check::Clear | Check::Hidden => None,
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    #[test]
    fn all_day_conflicts_follow_local_midnights_and_ignore_adjacent_meetings() {
        let west = TimeZone::get("America/Los_Angeles").unwrap();
        let midnight = |day| {
            date(2026, 3, day)
                .at(0, 0, 0, 0)
                .to_zoned_datetime(TimeZone::UTC)
                .unwrap()
                .timestamp()
                .as_second()
        };
        let day = Interval::new(midnight(8), midnight(9), true, &west).unwrap();
        assert_eq!(day.end - day.start, 23 * 3600);
        assert!(!day.touches(Interval {
            start: day.start - 1,
            end: day.start
        }));
        assert!(!day.touches(Interval {
            start: day.end,
            end: day.end + 1
        }));
        assert!(day.touches(Interval {
            start: day.end - 1,
            end: day.end + 1
        }));
    }
}
