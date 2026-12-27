//! The dates an export takes, as whole days of the system's calendar.

use jiff::{ToSpan, civil::Date, tz::TimeZone};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Period {
    All,
    Week,
    Month,
    Quarter,
    ThisYear,
    LastYear,
    Custom,
}

impl Period {
    pub(super) const ALL: [Self; 7] = [
        Self::All,
        Self::Week,
        Self::Month,
        Self::Quarter,
        Self::ThisYear,
        Self::LastYear,
        Self::Custom,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "data.export.period.all",
            Self::Week => "data.export.period.week",
            Self::Month => "data.export.period.month",
            Self::Quarter => "data.export.period.quarter",
            Self::ThisYear => "data.export.period.this_year",
            Self::LastYear => "data.export.period.last_year",
            Self::Custom => "data.export.period.custom",
        }
    }

    /// The first second taken and the first one no longer taken, `None` where
    /// the period is open. `picked` are the first and last day of
    /// [`Custom`](Self::Custom). `None` for days outside the calendar.
    pub(super) fn bounds(
        self,
        picked: (Option<Date>, Option<Date>),
        today: Date,
        zone: &TimeZone,
    ) -> Option<(Option<i64>, Option<i64>)> {
        let (first, last) = match self {
            Self::All => (None, None),
            Self::Week => (Some(today.checked_sub(6.days()).ok()?), None),
            Self::Month => (Some(today.checked_sub(29.days()).ok()?), None),
            Self::Quarter => (Some(today.checked_sub(3.months()).ok()?), None),
            Self::ThisYear => (Some(today.first_of_year()), None),
            Self::LastYear => {
                let last = today.first_of_year().yesterday().ok()?;
                (Some(last.first_of_year()), Some(last))
            }
            Self::Custom => picked,
        };
        let since = match first {
            Some(day) => Some(midnight(day, zone)?),
            None => None,
        };
        let before = match last {
            Some(day) => Some(midnight(day.tomorrow().ok()?, zone)?),
            None => None,
        };
        Some((since, before))
    }
}

fn midnight(day: Date, zone: &TimeZone) -> Option<i64> {
    day.to_zoned_datetime(zone.clone())
        .ok()
        .map(|at| at.timestamp().as_second())
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    const DAY: i64 = 86_400;

    #[test]
    fn a_custom_period_takes_its_last_day_whole_and_may_be_open() {
        let bounds =
            |first, last| Period::Custom.bounds((first, last), date(2026, 12, 27), &TimeZone::UTC);
        let first = date(1970, 1, 2);
        assert_eq!(
            bounds(Some(first), Some(first)),
            Some((Some(DAY), Some(2 * DAY)))
        );
        assert_eq!(bounds(None, Some(first)), Some((None, Some(2 * DAY))));
        assert_eq!(bounds(None, None), Some((None, None)));
    }

    #[test]
    fn last_year_ends_where_this_year_begins() {
        let bounds = |period: Period| period.bounds((None, None), date(2026, 3, 1), &TimeZone::UTC);
        let (Some(last), Some(this)) = (bounds(Period::LastYear), bounds(Period::ThisYear)) else {
            panic!("no bounds");
        };
        assert_eq!(last.1, this.0);
        assert_eq!(this.1, None);
        assert_eq!(
            last.1.zip(last.0).map(|(end, start)| end - start),
            Some(365 * DAY)
        );
    }

    #[test]
    fn a_day_the_clocks_change_is_taken_whole() {
        // Berlin's 25 October 2026 has 25 hours.
        let zone = TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        let day = Some(date(2026, 10, 25));
        let (since, before) = Period::Custom
            .bounds((day, day), date(2026, 12, 27), &zone)
            .unwrap();
        assert_eq!(
            before.zip(since).map(|(end, start)| end - start),
            Some(DAY + 3600)
        );
    }
}
