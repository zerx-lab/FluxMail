//! The local schedule form and the per-message protection choice.

use std::time::Duration;

use fluxmail_proto::{CryptoScheme, HoldLimit, Protection, ScheduledSend};
use jiff::{
    SignedDuration, Timestamp,
    civil::DateTime,
    tz::{AmbiguousOffset, TimeZone},
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    ui::{self, ButtonSize, Icon, ModalPlacement, Variant},
};

pub(super) fn now() -> Option<Timestamp> {
    let age = SignedDuration::try_from_secs_f64(nsh_core::time::unix_ms() / 1000.0).ok()?;
    Timestamp::from_duration(age).ok()
}

pub(super) fn is_future(at: i64) -> bool {
    now().is_some_and(|now| at > now.as_second())
}

/// How long it is until `at`; `None` once it is here.
pub(super) fn until(at: i64) -> Option<Duration> {
    let seconds = at.checked_sub(now()?.as_second())?;
    u64::try_from(seconds)
        .ok()
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
}

/// Refuses `at` as the time to send unless it is ahead, at a wall-clock time
/// that occurs once.
fn check_time(at: i64, zone: &TimeZone) -> Result<(), &'static str> {
    let twice = Timestamp::from_second(at).is_ok_and(|at| {
        zone.to_ambiguous_timestamp(zone.to_datetime(at))
            .unambiguous()
            .is_err()
    });
    if twice {
        return Err("compose.schedule.ambiguous");
    }
    if !is_future(at) {
        return Err("compose.schedule.future");
    }
    Ok(())
}

/// The error of picking `picked` in the field: a clock change skips it, so the
/// field shows the time after it instead.
fn pick_error(picked: DateTime, zone: &TimeZone) -> Option<&'static str> {
    matches!(
        zone.to_ambiguous_timestamp(picked).offset(),
        AmbiguousOffset::Gap { .. }
    )
    .then_some("compose.schedule.ambiguous")
}

/// A row that sets the time to `at`, named by the translation of `label` and
/// showing when that is.
fn preset_row(
    label: &'static str,
    id: &'static str,
    at: i64,
    fill: impl Fn(i64) + 'static,
) -> impl IntoElement {
    ui::sized_button(Variant::Ghost, ButtonSize::Md, tr(label))
        .test_id(id)
        .justify_between()
        .gap_3()
        .child(ui::note(move || {
            ui::short_message_date(at).unwrap_or_default()
        }))
        .on_press(move || fill(at))
}

/// Whether a server with `limit` holds a message until `at`.
fn within_limit(limit: HoldLimit, at: i64) -> bool {
    at <= limit.max_until
        && now()
            .is_some_and(|now| at.saturating_sub(now.as_second()) <= i64::from(limit.max_interval))
}

/// `hold_limit` is how long the account's server holds mail it cannot give
/// back, `None` when there is no such choice to offer. `current` is the time
/// the message is already scheduled for, which `on_unschedule` removes.
/// `on_schedule` takes the time and whether the server may hold the message.
pub(super) fn schedule_dialog(
    open: Signal<bool>,
    hold_limit: impl Fn() -> Option<HoldLimit> + Copy + 'static,
    current: Signal<Option<ScheduledSend>>,
    on_schedule: impl Fn(i64, bool) + Clone + 'static,
    on_unschedule: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    when(open, move || {
        let planned = current.get_untracked().filter(|send| is_future(send.at));
        let server_hold = signal(planned.is_some_and(|send| send.server_hold));
        let zone = ui::system_zone();
        let zone_unknown = zone.is_none();
        // The time it has, else an hour from now, to the minute.
        let value = signal(
            zone.as_ref()
                .and_then(|_| match planned {
                    Some(send) => Some(send.at),
                    None => ui::now_seconds()?.checked_add(3600),
                })
                .map(|at| at.saturating_sub(at.rem_euclid(60))),
        );
        let error = signal(zone_unknown.then_some("compose.schedule.zone_unavailable"));
        let fill = move |at: i64| {
            value.set(Some(at));
            error.set(None);
        };
        let presets: Vec<_> = [
            (
                "mail.action.later_today",
                "schedule-later-today",
                ui::snooze_later_today(),
            ),
            (
                "mail.action.tomorrow_morning",
                "schedule-tomorrow-morning",
                ui::snooze_tomorrow_morning(),
            ),
            (
                "mail.action.next_week",
                "schedule-next-week",
                ui::snooze_next_week(),
            ),
        ]
        .into_iter()
        .filter(|_| !zone_unknown)
        .filter_map(|(label, id, at)| at.map(|at| preset_row(label, id, at, fill)))
        .collect();
        let close = move || open.set(false);
        let zone = stored(zone);
        let on_schedule = on_schedule.clone();
        let schedule = move || {
            let Some(at) = value.get_untracked() else {
                return;
            };
            let result = zone.with(|zone| {
                let zone = zone.as_ref().ok_or("compose.schedule.zone_unavailable")?;
                check_time(at, zone)
            });
            match result {
                Ok(()) => {
                    let limit = untracked(hold_limit).filter(|_| server_hold.get_untracked());
                    if limit.is_some_and(|limit| !within_limit(limit, at)) {
                        error.set(Some("compose.schedule.beyond_server"));
                        return;
                    }
                    close();
                    on_schedule(at, limit.is_some());
                }
                Err(key) => error.set(Some(key)),
            }
        };
        let title = tr("compose.schedule.title");
        let placement = if ui::is_compact() {
            ModalPlacement::Fill
        } else {
            ModalPlacement::Center
        };
        ui::modal(
            title,
            px(440.0),
            placement,
            close,
            view()
                .when(placement == ModalPlacement::Fill, |body| body.flex_1())
                .child(ui::dialog_title(title, close))
                .child(
                    ui::dialog_body()
                        .gap_3()
                        .child(view().gap_1().children(presets))
                        .child(
                            ui::date_time_field(
                                "compose.schedule.local_time",
                                value,
                                "calendar.pick_time",
                            )
                            .disabled(move || zone_unknown)
                            .on_pick(move |picked| {
                                error.set(zone.with(|zone| {
                                    zone.as_ref().and_then(|zone| pick_error(picked, zone))
                                }));
                            }),
                        )
                        // An unknown zone is not the one the field would show.
                        .child(when(
                            move || !zone_unknown,
                            || {
                                ui::note(move || {
                                    SharedString::from(nsh_core::t!(
                                        "compose.schedule.timezone",
                                        zone = locale_settings().time_zone.to_string()
                                    ))
                                })
                            },
                        ))
                        .child(ui::note(move || {
                            SharedString::from(nsh_core::t!("compose.schedule.outbox_hint"))
                        }))
                        .child(when(
                            move || hold_limit().is_some(),
                            move || {
                                ui::switch_row(
                                    "compose.schedule.server_hold",
                                    Some("compose.schedule.server_hold_hint"),
                                    move || server_hold.get(),
                                    move |on| {
                                        server_hold.set(on);
                                        error.set(None);
                                    },
                                )
                            },
                        ))
                        .child(when(
                            move || error.get().is_some(),
                            move || {
                                ui::inline_error(move || {
                                    SharedString::from(
                                        error
                                            .get()
                                            .map(|key| nsh_core::t!(key))
                                            .unwrap_or_default(),
                                    )
                                })
                            },
                        )),
                )
                .child(ui::dialog_footer(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .justify_end()
                        .flex_1()
                        .gap_2()
                        .child(when(
                            move || planned.is_some(),
                            move || {
                                ui::sized_button(
                                    Variant::Outline,
                                    ButtonSize::Md,
                                    tr("compose.schedule.clear"),
                                )
                                .on_press(move || {
                                    close();
                                    on_unschedule();
                                })
                            },
                        ))
                        .child(
                            ui::sized_button(Variant::Outline, ButtonSize::Md, tr("common.cancel"))
                                .on_press(close),
                        )
                        .child(
                            ui::sized_button(
                                Variant::Primary,
                                ButtonSize::Md,
                                tr("compose.schedule.confirm"),
                            )
                            .disabled(move || value.get().is_none())
                            .on_press(schedule),
                        ),
                )),
        )
    })
}

fn protection_key(option: Option<Protection>) -> &'static str {
    match option.map(|option| (option.scheme, option.sign, option.encrypt)) {
        Some((CryptoScheme::OpenPgp, true, true)) => "compose.protection.pgp_both",
        Some((CryptoScheme::OpenPgp, true, false)) => "compose.protection.pgp_sign",
        Some((CryptoScheme::OpenPgp, false, true)) => "compose.protection.pgp_encrypt",
        Some((CryptoScheme::Smime, true, true)) => "compose.protection.smime_both",
        Some((CryptoScheme::Smime, true, false)) => "compose.protection.smime_sign",
        Some((CryptoScheme::Smime, false, true)) => "compose.protection.smime_encrypt",
        _ => "compose.protection.none",
    }
}

/// The protection in use, or what the choice is about while there is none.
fn protection_label(protection: Signal<Option<Protection>>) -> String {
    match protection.get() {
        None => nsh_core::t!("compose.protection.title"),
        option => nsh_core::t!(protection_key(option)),
    }
}

fn protection_items(
    protection: Signal<Option<Protection>>,
    busy: Signal<bool>,
    mark_dirty: impl Fn() + Copy + 'static,
) -> Vec<AnyElement> {
    // Choosing what is already in use counts too: it settles that a message
    // whose keys could not be checked goes as it is.
    let choose = move |option| {
        if !busy.get_untracked() {
            protection.set(option);
            mark_dirty();
        }
    };
    let item = move |option| {
        ui::check_menu_item(
            tr(protection_key(option)),
            move || protection.get() == option,
            move || choose(option),
        )
        .disabled(busy)
        .into_element()
    };
    let choices = move |scheme| {
        [(true, false), (false, true), (true, true)].map(|(sign, encrypt)| {
            item(Some(Protection {
                scheme,
                sign,
                encrypt,
                inline: false,
            }))
        })
    };
    let mut items = vec![item(None), ui::menu_separator().into_element()];
    items.extend(choices(CryptoScheme::OpenPgp));
    items.push(ui::menu_separator().into_element());
    items.extend(choices(CryptoScheme::Smime));
    items
}

pub(super) fn protection_menu(
    protection: Signal<Option<Protection>>,
    busy: Signal<bool>,
    mark_dirty: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    ui::trailing_menu(ui::menu_button(
        ui::ButtonSize::Sm,
        move || protection_label(protection),
        tr("compose.protection.title"),
    ))
    .children(protection_items(protection, busy, mark_dirty))
}

/// [`protection_menu`] as a row of another menu.
pub(super) fn protection_submenu(
    protection: Signal<Option<Protection>>,
    busy: Signal<bool>,
    mark_dirty: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    ui::submenu(
        Some(Icon::ShieldCheck),
        move || protection_label(protection),
        move || protection_items(protection, busy, mark_dirty),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_refused_in_the_past_and_around_a_clock_change() {
        let zone = TimeZone::get("America/New_York").unwrap();
        let wall = |year, month, day, hour, minute| {
            DateTime::new(year, month, day, hour, minute, 0, 0).unwrap()
        };
        // What the field holds for a wall-clock time.
        let held = |at: DateTime| {
            at.to_zoned_datetime(zone.clone())
                .unwrap()
                .timestamp()
                .as_second()
        };
        let check = |at: DateTime| check_time(held(at), &zone);

        assert_eq!(check(wall(2090, 1, 19, 22, 17)), Ok(()));
        assert_eq!(
            check(wall(2000, 2, 20, 22, 17)),
            Err("compose.schedule.future")
        );
        // The hour the clocks go back through occurs twice.
        let twice = wall(2090, 11, 5, 1, 30);
        assert_eq!(check(twice), Err("compose.schedule.ambiguous"));
        assert_eq!(pick_error(twice, &zone), None);
        // The hour they skip never occurs: picking it says so, and the time
        // the field then holds can be scheduled.
        let never = wall(2090, 3, 12, 2, 30);
        assert_eq!(pick_error(never, &zone), Some("compose.schedule.ambiguous"));
        assert_eq!(check(never), Ok(()));
        assert_eq!(pick_error(wall(2090, 3, 12, 3, 30), &zone), None);
    }
}
