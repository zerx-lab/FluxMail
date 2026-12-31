//! A date and time field: a field-shaped trigger showing the chosen moment
//! that opens a calendar with a time of day under it. The value is Unix
//! seconds; the calendar and the time are in the system's time zone.

use std::rc::Rc;

use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use jiff::{Timestamp, civil};
use nsh_base::{
    CalendarEntry, CalendarItemKind, CalendarMonth, DateTime, HourCycle, Matcher, MenuPresentation,
    PickedDate, TimeFieldSegmentEntry, TimeOfDay, TimePrecision, TimeSegment, date_picker, theme,
};
use nsh_core::{
    element::{Style, StyleRefinement},
    prelude::*,
};

use super::{
    date::{local_zone, now, short_date, short_message_date},
    dialog::scrim,
    field::field_heading,
    form::setting,
    glass::{Host, material},
    icon::{Icon, IconSize, icon},
    menu::{docked, surface},
    motion::{INSTANT_MS, popup_away, popup_motion},
    tokens::{HAIRLINE, RING_WIDTH, control_height},
};
use crate::i18n::tr;

/// The time a day takes when it is picked before any time is set.
const DEFAULT_HOUR: u32 = 9;

/// Room the clear button takes at the trigger's end, before its chevron.
const CLEAR_SLOT: Points = px(28.0);

const WEEKDAYS: [&str; 7] = [
    "calendar.weekday.0",
    "calendar.weekday.1",
    "calendar.weekday.2",
    "calendar.weekday.3",
    "calendar.weekday.4",
    "calendar.weekday.5",
    "calendar.weekday.6",
];

const MONTHS: [&str; 12] = [
    "calendar.month.1",
    "calendar.month.2",
    "calendar.month.3",
    "calendar.month.4",
    "calendar.month.5",
    "calendar.month.6",
    "calendar.month.7",
    "calendar.month.8",
    "calendar.month.9",
    "calendar.month.10",
    "calendar.month.11",
    "calendar.month.12",
];

/// A labelled date and time field editing `value` (Unix seconds, `None`
/// for unset).
pub(crate) struct DateTimeField {
    label: &'static str,
    value: Signal<Option<i64>>,
    placeholder: &'static str,
    clearable: bool,
    inline: bool,
    after: Option<Rc<dyn Fn() -> Option<i64>>>,
    past: bool,
    date_only: Option<Rc<dyn Fn() -> bool>>,
    disabled: Option<Rc<dyn Fn() -> bool>>,
    on_edit: Option<Rc<dyn Fn()>>,
    on_pick: Option<Rc<dyn Fn(civil::DateTime)>>,
}

/// A field named by the translation of `label` that edits `value`, showing
/// the translation of `placeholder` while unset.
pub(crate) fn date_time_field(
    label: &'static str,
    value: Signal<Option<i64>>,
    placeholder: &'static str,
) -> DateTimeField {
    DateTimeField {
        label,
        value,
        placeholder,
        clearable: false,
        inline: false,
        after: None,
        past: false,
        date_only: None,
        disabled: None,
        on_edit: None,
        on_pick: None,
    }
}

impl DateTimeField {
    /// Gives a set field a clear button: it may stay empty.
    pub(crate) fn clearable(mut self) -> Self {
        self.clearable = true;
        self
    }

    /// A form's row: the label at its start, the field at its end.
    pub(crate) fn inline(mut self) -> Self {
        self.inline = true;
        self
    }

    /// The moment this field comes after (a period's start, tracked): days
    /// before its day cannot be picked, the calendar opens on its month and
    /// a picked day takes its time of day.
    pub(crate) fn after(mut self, start: impl Fn() -> Option<i64> + 'static) -> Self {
        self.after = Some(Rc::new(start));
        self
    }

    /// Lets days before today be picked: what the field dates may be over.
    pub(crate) fn past(mut self) -> Self {
        self.past = true;
        self
    }

    /// Shows and picks the day alone while `date_only` (tracked) holds; the
    /// value keeps its time of day for when it no longer does.
    pub(crate) fn date_only(mut self, date_only: impl Fn() -> bool + 'static) -> Self {
        self.date_only = Some(Rc::new(date_only));
        self
    }

    /// Keeps the picker closed while busy.
    pub(crate) fn disabled(mut self, disabled: impl Fn() -> bool + 'static) -> Self {
        self.disabled = Some(Rc::new(disabled));
        self
    }

    /// Runs after the user changed the value.
    pub(crate) fn on_edit(mut self, on_edit: impl Fn() + 'static) -> Self {
        self.on_edit = Some(Rc::new(on_edit));
        self
    }

    /// Sees each wall-clock time the user picks, whether or not the value
    /// changes: a clock change may make that time occur twice or never, which
    /// the value settles silently.
    pub(crate) fn on_pick(mut self, on_pick: impl Fn(civil::DateTime) + 'static) -> Self {
        self.on_pick = Some(Rc::new(on_pick));
        self
    }
}

impl IntoElement for DateTimeField {
    fn into_element(self) -> AnyElement {
        let Self {
            label,
            value,
            placeholder,
            clearable,
            inline,
            after,
            past,
            date_only,
            disabled,
            on_edit,
            on_pick,
        } = self;
        let date_only: Rc<dyn Fn() -> bool> = date_only.unwrap_or_else(|| Rc::new(|| false));
        let reduced = reduce_motion();
        let start: Rc<dyn Fn() -> Option<NaiveDateTime>> =
            Rc::new(move || after.as_ref().and_then(|start| start()).and_then(local));
        let first_day = {
            let start = start.clone();
            move || {
                let today = (!past)
                    .then(|| now(local_zone()).and_then(|at| naive(at.datetime())))
                    .flatten();
                let first = [today, start()].into_iter().flatten().max()?;
                Some(Matcher::interval(Some(first.date()), None))
            }
        };
        let opens_on = {
            let start = start.clone();
            move || start().map(|at| CalendarMonth(at.date()))
        };
        let default_time = move || {
            let nine = NaiveTime::from_hms_opt(DEFAULT_HOUR, 0, 0).unwrap_or(NaiveTime::MIN);
            Some(TimeOfDay(start().map_or(nine, |at| at.time())))
        };
        let hour_cycle = if locale_settings().hour_cycle.twelve_hour() {
            HourCycle::H12
        } else {
            HourCycle::H23
        };
        let name = move || Some(SharedString::from(nsh_core::t!(label)));
        let picks_day = Rc::clone(&date_only);
        let precision = Rc::clone(&date_only);
        let material = material(Host::Popup);
        let picker = date_picker()
            .value(move || DateTime::Single(value.get().and_then(local)))
            .on_change(move |picked: &PickedDate| {
                let held = value.get_untracked().and_then(local);
                let next = picked
                    .value
                    .start()
                    .map(|at| match held {
                        Some(held) if untracked(|| picks_day()) => at.date().and_time(held.time()),
                        _ => at,
                    })
                    .and_then(civil_time);
                if let (Some(on_pick), Some(at)) = (&on_pick, next) {
                    on_pick(at);
                }
                let next = next.and_then(unix_seconds);
                if value.get_untracked() != next {
                    value.set(next);
                    if let Some(on_edit) = &on_edit {
                        on_edit();
                    }
                }
            })
            .time_precision(move || (!precision()).then_some(TimePrecision::Minute))
            .hour_cycle(hour_cycle)
            .default_time(default_time)
            .default_month(opens_on)
            .disabled_matcher(first_day)
            .first_day_of_week(u32::from(locale_settings().first_day_of_week.number() % 7))
            .disabled(move || disabled.as_ref().is_some_and(|disabled| disabled()))
            .accessibility_label(name)
            .previous_accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!("calendar.previous")))
            })
            .next_accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!("calendar.next")))
            })
            .time_accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!("calendar.time")))
            })
            .cleanable(clearable)
            .clear_button(icon(Icon::Close, IconSize::Sm))
            .clear_button_accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!("common.clear")))
            })
            .clear_button_style(|s: StyleRefinement| {
                s.absolute()
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .right(px(36.0))
                    .w(CLEAR_SLOT)
                    .items_center()
                    .justify_center()
                    .text_color(move || theme().muted_foreground)
            })
            // By itself a calendar docks on every touch screen; here it
            // follows the menus, whose surface it has.
            .presentation(|| {
                if docked() {
                    MenuPresentation::Sheet
                } else {
                    MenuPresentation::Popover
                }
            })
            .offset(px(4.0))
            .popup_macos(move || material.popup_macos())
            .popup_windows(move || material.popup_windows())
            .popup_style(move |s: StyleRefinement| {
                let s = surface(s, material);
                popup_motion(if docked() { s.gap_2() } else { s.p_3().gap_2() }, reduced)
            })
            .backdrop_style(|s: StyleRefinement| s.bg(scrim))
            .popup_starting_style(|s: StyleRefinement| popup_away(s, true, Align::Start))
            .popup_ending_style(|s: StyleRefinement| popup_away(s, true, Align::Start))
            .calendar_class("gap-2")
            .header_class("flex-row items-center justify-between")
            .row_class("flex-row justify-between")
            .item_class(
                "h-8 min-w-8 px-1 items-center justify-center rounded-md text-sm \
                 text-foreground hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring \
                 selected:bg-primary selected:text-primary-foreground selected:hover:bg-primary \
                 data-today:border data-today:border-primary \
                 data-outside:opacity-65 disabled:opacity-60",
            )
            .render_item(|entry: &CalendarEntry| calendar_item(entry))
            .time_class("flex-row items-center justify-between pt-2 border-t border-border")
            .time_label(
                text(tr("calendar.time"))
                    .text_sm()
                    .text_color(move || theme().muted_foreground),
            )
            .time_field_class(
                "flex-row items-center h-8 px-2 rounded-md border border-input bg-card",
            )
            .segment_class("text-sm tabular-nums px-0.5 rounded-sm focus:bg-accent")
            .render_segment(|entry: &TimeFieldSegmentEntry| time_segment(entry))
            .separator_class("text-sm text-muted-foreground")
            .trigger(trigger(value, placeholder, clearable, date_only));
        if inline {
            // A date with its year does not fit the width a phone's selects
            // share.
            return setting(tr(label)).text_field(picker).into_element();
        }
        view()
            .gap_1()
            .child(field_heading(label, false))
            .child(picker)
            .into_element()
    }
}

/// The field-shaped button that opens the calendar: a calendar glyph, the
/// moment in the system's date format (the placeholder while unset) and a
/// chevron.
fn trigger(
    value: Signal<Option<i64>>,
    placeholder: &'static str,
    clearable: bool,
    date_only: Rc<dyn Fn() -> bool>,
) -> View {
    let shown = move || {
        value.get().and_then(|at| {
            if date_only() {
                Some(short_date(at).into())
            } else {
                short_message_date(at)
            }
        })
    };
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .min_h(control_height())
        .px_3()
        .rounded(move || theme().radius)
        .bg(move || theme().card)
        .border(HAIRLINE)
        .border_color(move || theme().input)
        .hover(|s| s.bg(move || theme().accent))
        .expanded_style(Style::from(
            StyleRefinement::default().border_color(move || theme().ring),
        ))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .transition_colors()
        .duration(INSTANT_MS)
        .child(icon(Icon::Calendar, IconSize::Sm).text_color(move || theme().muted_foreground))
        .child(
            text(move || shown().unwrap_or_else(|| nsh_core::t!(placeholder).into()))
                .flex_1()
                .truncate()
                .text_sm()
                .text_color(move || {
                    if value.with(Option::is_some) {
                        theme().foreground
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
        .child(view().w(move || {
            if clearable && value.with(Option::is_some) {
                CLEAR_SLOT
            } else {
                px(0.0)
            }
        }))
        .child(icon(Icon::ChevronDown, IconSize::Sm).text_color(move || theme().muted_foreground))
}

/// An item of the calendar: Previous and Next as chevrons, the weekdays,
/// months and year in the app's language, a day as its number (today's
/// bolder).
fn calendar_item(entry: &CalendarEntry) -> AnyElement {
    let index = |offset: i32| usize::try_from(entry.value - offset).ok();
    match entry.kind {
        CalendarItemKind::Previous => icon(Icon::ChevronLeft, IconSize::Sm).into_element(),
        CalendarItemKind::Next => icon(Icon::ChevronRight, IconSize::Sm).into_element(),
        CalendarItemKind::Weekday => match index(0).and_then(|i| WEEKDAYS.get(i)) {
            Some(key) => text(tr(key))
                .text_xs()
                .text_color(move || theme().muted_foreground)
                .into_element(),
            None => text(entry.value.to_string()).into_element(),
        },
        CalendarItemKind::MonthToggle | CalendarItemKind::Month => {
            match index(1).and_then(|i| MONTHS.get(i)) {
                Some(key) => text(tr(key)).font_weight(FontWeight::MEDIUM).into_element(),
                None => text(entry.value.to_string()).into_element(),
            }
        }
        CalendarItemKind::YearToggle => {
            let year = entry.value;
            text(move || nsh_core::t!("calendar.year", year = year))
                .font_weight(FontWeight::MEDIUM)
                .into_element()
        }
        _ => text(entry.value.to_string())
            .font_weight(if entry.today {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .into_element(),
    }
}

/// A segment of a time field: its number, or its half of the day in the
/// app's language.
pub(crate) fn time_segment(entry: &TimeFieldSegmentEntry) -> Text {
    if entry.segment != TimeSegment::Period {
        return text(entry.label.clone());
    }
    text(tr(if entry.value == 0 {
        "time.am"
    } else {
        "time.pm"
    }))
}

/// `seconds` as a wall-clock moment in the system's time zone, to the
/// minute.
fn local(seconds: i64) -> Option<NaiveDateTime> {
    let at = Timestamp::from_second(seconds)
        .ok()?
        .to_zoned_datetime(local_zone());
    naive(at.datetime())
}

fn naive(at: civil::DateTime) -> Option<NaiveDateTime> {
    NaiveDate::from_ymd_opt(
        i32::from(at.year()),
        u32::try_from(at.month()).ok()?,
        u32::try_from(at.day()).ok()?,
    )?
    .and_hms_opt(
        u32::try_from(at.hour()).ok()?,
        u32::try_from(at.minute()).ok()?,
        0,
    )
}

fn civil_time(at: NaiveDateTime) -> Option<civil::DateTime> {
    civil::DateTime::new(
        i16::try_from(at.year()).ok()?,
        i8::try_from(at.month()).ok()?,
        i8::try_from(at.day()).ok()?,
        i8::try_from(at.hour()).ok()?,
        i8::try_from(at.minute()).ok()?,
        0,
        0,
    )
    .ok()
}

/// A wall-clock moment in the system's time zone as Unix seconds; a time
/// skipped by a clock change takes the later offset's reading.
fn unix_seconds(at: civil::DateTime) -> Option<i64> {
    at.to_zoned_datetime(local_zone())
        .ok()
        .map(|at| at.timestamp().as_second())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use nsh_core::{
        Size,
        platform::{Idiom, Os},
    };
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;

    #[component]
    fn FieldFixture() -> impl IntoElement {
        let value = signal(None::<i64>);
        view()
            .p_4()
            .child(view().w(px(240.0)).child(date_time_field(
                "calendar.field.start",
                value,
                "calendar.pick_time",
            )))
    }

    #[test]
    fn a_wide_tablet_opens_the_calendar_at_its_field() {
        const FIELD: &str = "text:Choose a date";
        const PREVIOUS: &str = "label:Previous month";

        let mut config = EngineConfig {
            viewport: Size::new(px(834.0), px(1194.0)),
            ..EngineConfig::new(
                Root::of::<FieldFixture>().translations(crate::i18n::translations()),
            )
        };
        config.environment.os = Os::Ios;
        config.environment.idiom = Idiom::Pad;
        config.environment.horizontal_size_class = Some(SizeClass::Regular);
        config.environment.vertical_size_class = Some(SizeClass::Regular);
        config.environment.safe_area.bottom = px(20.0);
        let mut app = Headless::start(config).unwrap();
        app.wait_for(FIELD).unwrap();
        app.press(FIELD).unwrap();
        app.wait_for(PREVIOUS).unwrap();
        app.wait_until(
            "the calendar just under its field",
            Duration::from_secs(5),
            |screen| {
                let bounds = |selector| {
                    let layout = screen.layout(selector).ok().flatten();
                    layout.map(|layout| layout.bounds)
                };
                bounds(FIELD)
                    .zip(bounds(PREVIOUS))
                    .is_some_and(|(field, previous)| {
                        let gap = previous.top() - field.bottom();
                        gap > px(0.0) && gap < px(80.0)
                    })
            },
        )
        .unwrap();
    }
}
