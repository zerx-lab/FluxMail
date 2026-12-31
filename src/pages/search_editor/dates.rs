//! Rolling windows stay relative in a saved search. A fixed range can
//! refer to the message date or to the time the server filed the message.

use crate::{i18n::tr, store::Message, ui};
use fluxmail_proto::SearchCriteria;
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use nsh_core::prelude::*;

const DAY: u32 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Period {
    Sent,
    Filed,
    LastDay,
    LastWeek,
    LastThirty,
    OlderNinety,
    Keep,
}

impl Period {
    const ALL: [Self; 7] = [
        Self::Sent,
        Self::Filed,
        Self::LastDay,
        Self::LastWeek,
        Self::LastThirty,
        Self::OlderNinety,
        Self::Keep,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Sent => "mail.advanced.sent_dates",
            Self::Filed => "mail.advanced.filed_dates",
            Self::LastDay => "mail.advanced.last_day",
            Self::LastWeek => "mail.advanced.last_week",
            Self::LastThirty => "mail.advanced.last_thirty",
            Self::OlderNinety => "mail.advanced.older_ninety",
            Self::Keep => "mail.advanced.keep_dates",
        }
    }

    fn from_criteria(c: &SearchCriteria) -> Self {
        let message = c.since.is_some() || c.before.is_some();
        let filed = c.saved_since.is_some() || c.saved_before.is_some();
        match (message, filed, c.younger_than, c.older_than) {
            (_, false, None, None) => Self::Sent,
            (false, true, None, None) => Self::Filed,
            (false, false, Some(DAY), None) => Self::LastDay,
            (false, false, Some(age), None) if age == 7 * DAY => Self::LastWeek,
            (false, false, Some(age), None) if age == 30 * DAY => Self::LastThirty,
            (false, false, None, Some(age)) if age == 90 * DAY => Self::OlderNinety,
            // Imported searches can have combined bounds or a custom age.
            _ => Self::Keep,
        }
    }

    fn fixed(self) -> bool {
        matches!(self, Self::Sent | Self::Filed)
    }

    fn set(self, c: &mut SearchCriteria, dates: Dates) {
        if self == Self::Keep {
            return;
        }
        (c.since, c.before) = if self == Self::Sent {
            dates
        } else {
            (None, None)
        };
        (c.saved_since, c.saved_before) = if self == Self::Filed {
            dates
        } else {
            (None, None)
        };
        c.younger_than = match self {
            Self::LastDay => Some(DAY),
            Self::LastWeek => Some(7 * DAY),
            Self::LastThirty => Some(30 * DAY),
            _ => None,
        };
        c.older_than = (self == Self::OlderNinety).then_some(90 * DAY);
    }
}

#[derive(Clone, Copy)]
pub(super) struct DateFilter {
    selected: Signal<Period>,
    since: Signal<String>,
    through: Signal<String>,
}

impl DateFilter {
    pub(super) fn new(c: &SearchCriteria, zone: &TimeZone) -> Self {
        let initial = Period::from_criteria(c);
        let bounds = if initial == Period::Filed {
            (c.saved_since, c.saved_before)
        } else {
            (c.since, c.before)
        };
        Self {
            selected: signal(initial),
            since: signal(date_label(bounds.0, false, zone)),
            through: signal(date_label(bounds.1, true, zone)),
        }
    }

    pub(super) fn apply(self, c: &mut SearchCriteria, zone: &TimeZone) -> Result<(), &'static str> {
        let selected = self.selected.get_untracked();
        let dates = if selected.fixed() {
            let original = if selected == Period::Filed {
                (c.saved_since, c.saved_before)
            } else {
                (c.since, c.before)
            };
            range(
                (&self.since.get_untracked(), &self.through.get_untracked()),
                original,
                zone,
            )?
        } else {
            (None, None)
        };
        selected.set(c, dates);
        Ok(())
    }

    pub(super) fn fields(
        self,
        busy: Signal<bool>,
        issue: Signal<Option<Message>>,
    ) -> impl IntoElement {
        let chosen = self.selected;
        let original = chosen.get_untracked();
        let caption = tr("mail.advanced.period");
        let select = ui::menu(
            ui::dropdown_field_trigger(
                move || SharedString::from(nsh_core::t!(chosen.get().name())),
                caption,
                move || !busy.get(),
            ),
            false,
        )
        .children(
            Period::ALL
                .into_iter()
                .filter(move |choice| *choice != Period::Keep || original == Period::Keep)
                .map(move |choice| {
                    ui::check_menu_item(
                        tr(choice.name()),
                        move || chosen.get() == choice,
                        move || {
                            chosen.set(choice);
                            issue.set(None);
                        },
                    )
                    .disabled(busy)
                }),
        );
        let fixed = move || chosen.get().fixed();
        let bound = move |label, value| {
            ui::text_field(label, value)
                .inline()
                .code()
                .disabled(move || busy.get())
        };
        view()
            .gap_1p5()
            .child(
                ui::form()
                    .row(ui::setting(caption).field(select))
                    .row_when(fixed, move || bound("mail.advanced.since", self.since))
                    .row_when(fixed, move || bound("mail.advanced.through", self.through)),
            )
            .child(dynamic(move || {
                let active = chosen.get();
                if active.fixed() {
                    view()
                        .gap_1p5()
                        .child(ui::caption(tr("mail.advanced.days")))
                        .child(
                            (active == Period::Filed)
                                .then(|| ui::caption(tr("mail.advanced.filed_hint"))),
                        )
                        .into_element()
                } else {
                    let key = if active == Period::Keep {
                        "mail.advanced.keep_hint"
                    } else {
                        "mail.advanced.rolling_hint"
                    };
                    ui::caption(tr(key)).into_element()
                }
            }))
    }
}

fn date_label(boundary: Option<i64>, exclusive: bool, zone: &TimeZone) -> String {
    boundary
        .and_then(|at| at.checked_sub(i64::from(exclusive)))
        .and_then(|at| Timestamp::from_second(at).ok())
        .map(|ts| ts.to_zoned_datetime(zone.clone()).date().to_string())
        .unwrap_or_default()
}

type Dates = (Option<i64>, Option<i64>);

fn range(entered: (&str, &str), existing: Dates, zone: &TimeZone) -> Result<Dates, &'static str> {
    let parse = |value: &str, original: Option<i64>, exclusive: bool| {
        let value = value.trim();
        if value == date_label(original, exclusive, zone) {
            // Keep a saved search with a sub-day cutoff precise when editing
            // a different criterion, also after a change of time zone.
            return Ok(original);
        }
        if value.is_empty() {
            return Ok(None);
        }
        let invalid = "mail.advanced.invalid_date";
        let mut date = value.parse::<Date>().map_err(|_| invalid)?;
        if date.to_string() != value {
            return Err(invalid);
        }
        if exclusive {
            date = date.tomorrow().map_err(|_| invalid)?;
        }
        let at = date
            .at(0, 0, 0, 0)
            .to_zoned_datetime(zone.clone())
            .map_err(|_| invalid)?;
        if at.date() != date {
            return Err(invalid);
        }
        Ok(Some(at.timestamp().as_second()))
    };
    let start = parse(entered.0, existing.0, false)?;
    let end = parse(entered.1, existing.1, true)?;
    if start.zip(end).is_some_and(|(first, last)| first >= last) {
        return Err("mail.advanced.reversed");
    }
    Ok((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_modes_replace_only_dates_and_keep_nonstandard_windows_until_changed() {
        let original = SearchCriteria {
            unread: Some(true),
            before: Some(999),
            saved_since: Some(123),
            younger_than: Some(61),
            ..SearchCriteria::default()
        };
        assert_eq!(Period::from_criteria(&original), Period::Keep);
        let dates = (Some(5), Some(23));
        for mode in Period::ALL {
            let mut criteria = original.clone();
            mode.set(&mut criteria, dates);
            assert_eq!(Period::from_criteria(&criteria), mode);
            assert_eq!(criteria.unread, Some(true));
            if mode == Period::Keep {
                assert_eq!(criteria, original);
            } else if mode.fixed() {
                assert_eq!(criteria.older_than, None);
                assert_eq!(criteria.younger_than, None);
            } else {
                assert_eq!((criteria.since, criteria.before), (None, None));
                assert_eq!((criteria.saved_since, criteria.saved_before), (None, None));
                let first = criteria.resolve_relative(10_000_000);
                let later = criteria.resolve_relative(10_000_060);
                let boundary = |c: &SearchCriteria| c.since.or(c.before).unwrap();
                assert_eq!(boundary(&later), boundary(&first) + 60);
            }
        }
    }

    #[test]
    fn calendar_bounds_follow_the_local_day_and_preserve_precise_saved_cutoffs() {
        let zone = TimeZone::get("America/New_York").unwrap();
        for (day, hours) in [("2026-03-08", 23), ("2026-11-01", 25)] {
            let dates = range((day, day), (None, None), &zone).unwrap();
            assert_eq!(dates.1.unwrap() - dates.0.unwrap(), hours * 3600);
            assert_eq!(date_label(dates.1, true, &zone), day);
            let existing = (dates.0.map(|t| t + 1234), dates.1);
            assert_eq!(range((day, day), existing, &zone).unwrap(), existing);
        }
    }

    #[test]
    fn invalid_and_reversed_ranges_do_not_silently_broaden_a_search() {
        for dates in [
            ("2026-02-29", ""),
            ("2026-10-01", "2026-09-30"),
            ("2026-01-01T00:00", ""),
        ] {
            assert!(range(dates, (None, None), &TimeZone::UTC).is_err());
        }
    }
}
