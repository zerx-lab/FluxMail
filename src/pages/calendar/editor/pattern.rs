//! Editable weekly sets, ordinal weekdays and inclusive end dates. Only
//! recognize rules that can be written back exactly by these controls.
use super::*;
use fluxmail_proto::{CalendarPattern, CalendarPreviewTime, PatternException};

const CODES: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];
const POSITIONS: [(i8, &str); 6] = [
    (1, "calendar.pattern.first"),
    (2, "calendar.pattern.second"),
    (3, "calendar.pattern.third"),
    (4, "calendar.pattern.fourth"),
    (5, "calendar.pattern.fifth"),
    (-1, "calendar.pattern.last"),
];

fn weekday(date: Date) -> u8 {
    u8::try_from(date.weekday().to_monday_zero_offset()).unwrap_or_default()
}

fn bit(index: u8) -> u8 {
    1_u8.checked_shl(u32::from(index)).unwrap_or_default()
}

fn name(index: u8, short: bool) -> String {
    let today = model::today();
    let date = model::add_days(today, i64::from(index) - i64::from(weekday(today)));
    if short {
        model::short_weekday(date)
    } else {
        model::weekday_name(date)
    }
}

fn position(date: Date) -> i8 {
    (date.day() - 1) / 7 + 1
}

fn ordinal(value: i8) -> String {
    POSITIONS
        .iter()
        .find(|(index, _)| *index == value)
        .map(|(_, key)| nsh_core::t!(*key))
        .unwrap_or_default()
}

pub(super) fn family(repeat: Repeat) -> Repeat {
    match repeat {
        Repeat::WeeklyOn(_) => Repeat::WeeklyOn(0),
        Repeat::MonthlyOn(..) => Repeat::MonthlyOn(0, 0),
        other => other,
    }
}

pub(super) fn summary(repeat: Repeat) -> Option<String> {
    match repeat {
        Repeat::WeeklyOn(mask) => Some(nsh_core::t!(
            "calendar.pattern.weekly_summary",
            days = (0..7)
                .filter(|&day| mask & bit(day) != 0)
                .map(|day| name(day, true))
                .collect::<Vec<_>>()
                .join(" ")
        )),
        Repeat::MonthlyOn(rank, day) => Some(nsh_core::t!(
            "calendar.pattern.monthly_summary",
            position = ordinal(rank),
            weekday = name(day, false)
        )),
        _ => None,
    }
}

pub(super) fn accepts(repeat: Repeat, date: Date) -> bool {
    match repeat {
        Repeat::WeeklyOn(mask) => mask & bit(weekday(date)) != 0,
        Repeat::MonthlyOn(rank, day) => {
            weekday(date) == day
                && (position(date) == rank
                    || (rank == -1 && date.last_of_month().day() - date.day() < 7))
        }
        _ => true,
    }
}

pub(super) fn custom_rule(repeat: Repeat) -> Option<String> {
    match repeat {
        Repeat::WeeklyOn(mask) if mask != 0 => {
            let days = (0_u8..7)
                .filter(|&i| mask & bit(i) != 0)
                .filter_map(|i| CODES.get(usize::from(i)).copied())
                .collect::<Vec<_>>()
                .join(",");
            Some(format!("FREQ=WEEKLY;BYDAY={days}"))
        }
        Repeat::MonthlyOn(rank, day) if POSITIONS.iter().any(|(index, _)| *index == rank) => {
            let weekday = CODES.get(usize::from(day))?;
            Some(format!("FREQ=MONTHLY;BYDAY={rank}{weekday}"))
        }
        _ => None,
    }
}

pub(super) fn parse(rule: &str, first: Date) -> Option<Repeat> {
    let index = |code: &str| u8::try_from(CODES.iter().position(|&name| name == code)?).ok();
    let repeat = if let Some(list) = rule.strip_prefix("FREQ=WEEKLY;BYDAY=") {
        let mut mask = 0;
        for code in list.split(',') {
            mask |= bit(index(code)?);
        }
        Repeat::WeeklyOn(mask)
    } else {
        let day = rule.strip_prefix("FREQ=MONTHLY;BYDAY=")?;
        let pos = day.len().checked_sub(2)?;
        Repeat::MonthlyOn(day.get(..pos)?.parse().ok()?, index(day.get(pos..)?)?)
    };
    (accepts(repeat, first) && custom_rule(repeat)?.as_str() == rule).then_some(repeat)
}

/// An all-day UNTIL is a civil date. A TZID event ends at the last second
/// of the selected day in its own zone, expressed as UTC for iCalendar.
pub(super) fn until(start: &EventTime, day: Date) -> Option<String> {
    if start.all_day {
        return Some(day.strftime("%Y%m%d").to_string());
    }
    if start.zone == EventZone::Floating {
        return Some(format!("{}T235959", day.strftime("%Y%m%d")));
    }
    let at = zone_of(start)
        .to_ambiguous_timestamp(day.at(23, 59, 59, 0))
        .unambiguous()
        .ok()?;
    Some(
        at.to_zoned_datetime(TimeZone::UTC)
            .strftime("%Y%m%dT%H%M%SZ")
            .to_string(),
    )
}

pub(super) fn parse_until(start: &EventTime, raw: &str) -> Option<i64> {
    let date = Date::new(
        raw.get(0..4)?.parse().ok()?,
        raw.get(4..6)?.parse().ok()?,
        raw.get(6..8)?.parse().ok()?,
    )
    .ok()?;
    // The UTC spelling can fall on the next day relative to the event.
    let chosen = [0, -1, 1]
        .into_iter()
        .map(|days| model::add_days(date, days))
        .find(|&date| until(start, date).as_deref() == Some(raw))?;
    if chosen < own_day(start)? {
        return None;
    }
    model::at_hour(chosen, 12)
}

#[derive(Clone, Copy)]
pub(super) struct Controls {
    pub(super) repeat: Signal<Repeat>,
    pub(super) count: Signal<String>,
    pub(super) until: Signal<Option<i64>>,
    pub(super) series_zone: Memo<Option<String>>,
    pub(super) kept: bool,
}

impl Controls {
    fn selector(
        self,
        day: Memo<Option<Date>>,
        locked: impl Fn() -> bool + Copy + 'static,
        edited: impl Fn() + Copy + 'static,
    ) -> impl IntoElement {
        let shown = move || {
            REPEATS
                .into_iter()
                .chain(
                    self.kept
                        .then_some((Repeat::Kept, "calendar.repeat.custom")),
                )
                .find(|(candidate, _)| *candidate == family(self.repeat.get()))
                .map(|(_, key)| nsh_core::t!(key))
                .unwrap_or_default()
        };
        let items = REPEATS
            .into_iter()
            .chain(
                self.kept
                    .then_some((Repeat::Kept, "calendar.repeat.custom")),
            )
            .map(|(choice, key)| {
                ui::check_menu_item(
                    tr(key),
                    move || family(self.repeat.get()) == choice,
                    move || {
                        if family(self.repeat.get_untracked()) == choice {
                            return;
                        }
                        let date = day.get_untracked().unwrap_or_else(model::today);
                        self.repeat.set(match choice {
                            Repeat::WeeklyOn(_) => Repeat::WeeklyOn(bit(weekday(date))),
                            Repeat::MonthlyOn(..) => {
                                Repeat::MonthlyOn(position(date), weekday(date))
                            }
                            other => other,
                        });
                        edited();
                    },
                )
            })
            .collect();
        choice_field(element_ref(), "calendar.field.repeat", shown, locked, items)
    }

    fn days(
        self,
        locked: impl Fn() -> bool + Copy + 'static,
        edited: impl Fn() + Copy + 'static,
    ) -> impl IntoElement {
        let weekdays = (0_u8..7).map(move |day| {
            let flag = bit(day);
            let selected =
                move || matches!(self.repeat.get(), Repeat::WeeklyOn(mask) if mask & flag != 0);
            let set = move |on| {
                if let Repeat::WeeklyOn(mask) = self.repeat.get_untracked() {
                    self.repeat.set(Repeat::WeeklyOn(if on {
                        mask | flag
                    } else {
                        mask & !flag
                    }));
                    edited();
                }
            };
            view().min_w(px(128.0)).flex_1().child(
                ui::named_switch_row(move || name(day, false), String::new, selected, set)
                    .disabled(locked),
            )
        });
        view()
            .gap_2()
            .child(ui::caption(tr("calendar.pattern.days")))
            .child(view().flex_row().flex_wrap().gap_2().children(weekdays))
    }

    fn monthly(
        self,
        locked: impl Fn() -> bool + Copy + 'static,
        edited: impl Fn() + Copy + 'static,
    ) -> impl IntoElement {
        let rank = move || match self.repeat.get() {
            Repeat::MonthlyOn(pos, _) => pos,
            _ => 1,
        };
        let day = move || match self.repeat.get() {
            Repeat::MonthlyOn(_, day) => day,
            _ => 0,
        };
        let positions = POSITIONS
            .into_iter()
            .map(|(value, key)| {
                ui::check_menu_item(
                    tr(key),
                    move || rank() == value,
                    move || {
                        self.repeat.set(Repeat::MonthlyOn(value, untracked(day)));
                        edited();
                    },
                )
            })
            .collect();
        let weekdays = (0_u8..7)
            .map(|value| {
                ui::check_menu_item(
                    move || name(value, false),
                    move || day() == value,
                    move || {
                        self.repeat.set(Repeat::MonthlyOn(untracked(rank), value));
                        edited();
                    },
                )
            })
            .collect();
        view()
            .gap_2()
            .child(choice_field(
                element_ref(),
                "calendar.pattern.position",
                move || ordinal(rank()),
                locked,
                positions,
            ))
            .child(choice_field(
                element_ref(),
                "calendar.pattern.day",
                move || name(day(), false),
                locked,
                weekdays,
            ))
    }

    pub(super) fn options(
        self,
        day: Memo<Option<Date>>,
        locked: impl Fn() -> bool + Copy + 'static,
        edited: impl Fn() + Copy + 'static,
        align: impl Fn(Date) + Copy + 'static,
    ) -> impl IntoElement {
        let enabled = move || !matches!(self.repeat.get(), Repeat::Never | Repeat::Kept);
        view()
            .gap_3()
            .child(self.selector(day, locked, edited))
            .child(dynamic(move || {
                if !enabled() {
                    return None;
                }
                self.series_zone
                    .get()
                    .map(|zone| ui::note(nsh_core::t!("calendar.pattern.zone", zone = zone)))
            }))
            .child(when(
                move || matches!(self.repeat.get(), Repeat::WeeklyOn(_)),
                move || self.days(locked, edited),
            ))
            .child(when(
                move || matches!(self.repeat.get(), Repeat::MonthlyOn(..)),
                move || self.monthly(locked, edited),
            ))
            .child(dynamic(move || {
                let repeat = self.repeat.get();
                let first = day.get()?;
                if accepts(repeat, first) {
                    return None;
                }
                let next = (1..=120)
                    .map(|n| model::add_days(first, n))
                    .find(|&day| accepts(repeat, day));
                Some(
                    view()
                        .gap_2()
                        .child(ui::note(tr("calendar.pattern.first_error")))
                        .child(next.map(|day| {
                            ui::button(Variant::Outline, move || {
                                nsh_core::t!("calendar.pattern.align", date = model::day_title(day))
                            })
                            .disabled(locked)
                            .on_press(move || align(day))
                        }))
                        .into_element(),
                )
            }))
            .child(when(enabled, move || {
                view()
                    .gap_2()
                    .child(
                        ui::text_field("calendar.repeat.count", self.count)
                            .optional()
                            .disabled(move || locked() || self.until.get().is_some())
                            .on_edit(edited),
                    )
                    .child(
                        ui::date_time_field(
                            "calendar.pattern.until",
                            self.until,
                            "calendar.pattern.no_date",
                        )
                        .inline()
                        .clearable()
                        .date_only(|| true)
                        .past()
                        // Weekdays and UNTIL belong to the series, even
                        // if the local clock already says tomorrow.
                        .after(move || day.get().and_then(|d| model::at_hour(d, 12)))
                        .disabled(move || locked() || self.count.with(|s| !s.trim().is_empty()))
                        .on_edit(edited),
                    )
                    .child(ui::caption(tr("calendar.pattern.one_limit")))
            }))
    }
}

fn request(
    fields: &Fields,
    edit: &Edit,
    initial: &Fields,
) -> Result<Option<CalendarPattern>, &'static str> {
    let draft = fields.build_draft(edit, initial, Scope::Series)?;
    let Some(rule) = draft.recurrence else {
        return Ok(None);
    };
    Ok(Some(CalendarPattern {
        start: draft.start,
        end: draft.end.ok_or("calendar.end_after_start")?,
        rule,
        exdates: draft.exdates,
        exceptions: draft
            .overrides
            .into_iter()
            .map(|change| PatternException {
                instance: change.recurrence_id,
                start: change.start,
                end: change.end,
                cancelled: change.cancelled,
            })
            .collect(),
    }))
}

fn label(slot: CalendarPreviewTime) -> Option<String> {
    let when = When {
        start: slot.start,
        end: slot.end,
        all_day: slot.all_day,
    };
    let (first, last) = when.days()?;
    if slot.all_day {
        return Some(if first == last {
            model::day_title(first)
        } else {
            model::days_title(first, last)
        });
    }
    let at = |stamp| {
        let date = Timestamp::from_second(stamp)
            .ok()?
            .to_zoned_datetime(ui::local_zone());
        Some(nsh_core::t!(
            "calendar.zone.date",
            date = model::day_title(date.date()),
            time = nsh_core::t!(
                "calendar.zone.offset",
                time = ui::wall_time(date.time()),
                offset = date.strftime("%:z").to_string()
            )
        ))
    };
    at(slot.start)
}

pub(super) fn preview(
    planner: Planner,
    scope: Signal<Scope>,
    fields: impl Fn() -> Fields + Copy + 'static,
    edit: Rc<Edit>,
    initial: Rc<Fields>,
) -> impl IntoElement {
    let visible = move || scope.get() == Scope::Series && fields().repeat != Repeat::Never;
    let current = computed(move || {
        if !visible() {
            return Ok(None);
        }
        request(&fields(), &edit, &initial)
    });
    let query = computed(move || {
        let pattern = current.get().ok()??;
        let from = if pattern.start.all_day {
            model::utc_midnight(planner.today.get())?
        } else {
            planner.now()
        };
        let zone = ui::calendar_zone(&ui::local_zone()).unwrap_or_else(|| "UTC".to_owned());
        Some((pattern, from, zone))
    });
    let times = resource(
        move || query.get(),
        move |request, _| async move {
            let (pattern, from, zone) = &request;
            let result = planner
                .store
                .calendar_repeat_preview(pattern.clone(), *from, zone.clone())
                .await?;
            Ok::<_, Message>((request, result))
        },
    );
    dynamic(move || {
        if !visible() {
            return None;
        }
        if let Err(key) = current.get() {
            return (key != "calendar.pattern.first_error")
                .then(|| ui::caption(tr(key)).into_element());
        }
        let key = query.get()?;
        if times.loading() {
            return Some(ui::caption(tr("calendar.pattern.loading")).into_element());
        }
        if times.error().is_some() {
            return Some(
                ui::retry_state("calendar.pattern.failed", move || times.refetch()).into_element(),
            );
        }
        let (loaded, items) = times.get()?;
        if loaded != key {
            return None;
        }
        if items.is_empty() {
            return Some(ui::note(tr("calendar.pattern.none")).into_element());
        }
        Some(
            view()
                .gap_1()
                .child(ui::caption(tr("calendar.pattern.preview")))
                .children(items.into_iter().filter_map(label).map(ui::note))
                .child(
                    (!key.0.exceptions.is_empty() || !key.0.exdates.is_empty())
                        .then(|| ui::caption(tr("calendar.pattern.exceptions"))),
                )
                .into_element(),
        )
    })
}

#[test]
fn keep_unsupported_rules_and_keep_the_inclusive_date_in_the_series_zone() {
    let day = Date::new(2030, 1, 25).unwrap();
    let issued = EventTime {
        seconds: 0,
        zone: EventZone::Named("America/Los_Angeles".to_owned()),
        all_day: false,
    };
    assert_eq!(until(&issued, day).as_deref(), Some("20300126T075959Z"));
    let summer = Date::new(2030, 6, 28).unwrap();
    assert_eq!(until(&issued, summer).as_deref(), Some("20300629T065959Z"));
    let mut floating = EventTime {
        zone: EventZone::Floating,
        ..issued
    };
    assert_eq!(until(&floating, day).as_deref(), Some("20300125T235959"));
    floating.all_day = true;
    assert_eq!(until(&floating, day).as_deref(), Some("20300125"));
    assert_eq!(
        parse("FREQ=MONTHLY;BYDAY=-1FR", day),
        Some(Repeat::MonthlyOn(-1, 4))
    );
    for custom in [
        "FREQ=WEEKLY;BYDAY=WE,MO,FR",
        "FREQ=WEEKLY;BYDAY=MO,WE",
        "FREQ=MONTHLY;BYDAY=-2FR",
        "FREQ=MONTHLY;BYDAY=FR;BYSETPOS=-1",
    ] {
        assert_eq!(parse(custom, day), None);
    }
}
