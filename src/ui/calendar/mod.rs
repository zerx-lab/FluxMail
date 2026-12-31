//! The calendar's looks: its toolbar, the month's weeks, the hour grid of a
//! day or a week, the year's months, the agenda, the small month beside
//! them, and what opens at an event. The page owns the dates and the
//! events; every text here is given (tracked) by it.

mod agenda;
mod card;
mod drag;
mod event;
mod hours;
mod month;
mod toolbar;
mod wheel;
mod year;

use nsh_core::prelude::*;

pub(crate) use agenda::{AgendaDate, agenda_day, agenda_event, agenda_now};
pub(crate) use card::{
    CardPlace, CardStage, card_action, card_answer, card_body, card_detail, card_footer,
    card_heading, card_person, card_popover, card_row, card_text, day_card, day_card_event,
    quick_actions, quick_form, quick_row, quick_save, time_input, title_input,
};
pub(crate) use drag::{Drops, drag_chip, draggable, drop_area, part_at};
pub(crate) use event::{
    BarPlace, EventLook, EventText, Stand, bar_base, event_bar, event_line, lane,
};
pub(crate) use hours::{
    BAND_TOP, HourGrid, TimeSlot, column_layer, day_heading, gripped, hour_block, hour_column,
    hour_event, hour_ghost, hour_grid, hour_grip, minute_offset, minute_share, now_line,
    offset_around, offset_before, offset_share, step_at, step_near, whole_day_band,
    whole_day_column,
};
pub(crate) use month::{
    DAY_NUMBER_LINE, DayLook, WEEKDAY_BAND, month_cell, month_grid, month_week, more_events,
    week_mark, weekday, weekday_band,
};
pub(crate) use toolbar::{
    calendar_toolbar, keyed_button, keyed_icon_button, period_switcher, week_badge, with_keys,
};
pub(crate) use wheel::{Turn, turnable};
pub(crate) use year::{
    MOST_DOTS, MiniLook, MiniToday, busy_dot, mini_blank, mini_day, mini_mark, mini_month,
    mini_week, mini_weekday, mini_weekdays, navigator, year_grid,
};

/// One event's line, the gap under it included.
pub(crate) const EVENT_LINE: Points = px(22.0);

/// The gap between the lines of two events, one over the other.
const LINE_GAP: f32 = 2.0;
