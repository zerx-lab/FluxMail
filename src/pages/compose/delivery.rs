//! The local schedule form and the per-message protection choice.

use fluxmail_proto::{CryptoScheme, HoldLimit, Protection};
use jiff::{
    SignedDuration, Timestamp, civil::DateTime, fmt::temporal::DateTimeParser, tz::TimeZone,
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    ui::{self, ButtonSize, Icon, ModalPlacement, Variant},
};

const LOCAL_FORMAT: &str = "%Y-%m-%d %H:%M";

pub(super) fn now() -> Option<Timestamp> {
    let age = SignedDuration::try_from_secs_f64(nsh_core::time::unix_ms() / 1000.0).ok()?;
    Timestamp::from_duration(age).ok()
}

pub(super) fn is_future(at: i64) -> bool {
    now().is_some_and(|now| at > now.as_second())
}

fn parse_local(input: &str, zone: &TimeZone) -> Result<i64, &'static str> {
    let input = input.trim();
    let local = DateTime::strptime(LOCAL_FORMAT, input).map_err(|_| "compose.schedule.invalid")?;
    if local.strftime(LOCAL_FORMAT).to_string() != input {
        return Err("compose.schedule.invalid");
    }
    let instant = zone
        .to_ambiguous_timestamp(local)
        .unambiguous()
        .map_err(|_| "compose.schedule.ambiguous")?;
    let at = instant.as_second();
    if !is_future(at) {
        return Err("compose.schedule.future");
    }
    Ok(at)
}

/// Whether a server with `limit` holds a message until `at`.
fn within_limit(limit: HoldLimit, at: i64) -> bool {
    at <= limit.max_until
        && now()
            .is_some_and(|now| at.saturating_sub(now.as_second()) <= i64::from(limit.max_interval))
}

/// `hold_limit` is how long the account's server holds mail it cannot give
/// back, `None` when there is no such choice to offer. `on_schedule` takes the
/// time and whether the server may hold the message.
pub(super) fn schedule_dialog(
    open: Signal<bool>,
    hold_limit: impl Fn() -> Option<HoldLimit> + Copy + 'static,
    on_schedule: impl Fn(i64, bool) + Clone + 'static,
) -> impl IntoElement {
    when(open, move || {
        let server_hold = signal(false);
        let zone_name = locale_settings().time_zone.to_string();
        let parser = DateTimeParser::new();
        let zone = parser
            .parse_time_zone(&zone_name)
            .or_else(|error| match zone_name.strip_prefix("GMT") {
                Some(offset) => parser.parse_time_zone(offset),
                None => Err(error),
            })
            .ok();
        let initial = zone
            .as_ref()
            .and_then(|zone| {
                now()?
                    .checked_add(SignedDuration::from_hours(1))
                    .ok()
                    .map(|at| {
                        at.to_zoned_datetime(zone.clone())
                            .strftime(LOCAL_FORMAT)
                            .to_string()
                    })
            })
            .unwrap_or_default();
        let value = signal(initial);
        let error = signal(
            zone.is_none()
                .then_some("compose.schedule.zone_unavailable"),
        );
        let close = move || open.set(false);
        let zone_unknown = zone.is_none();
        let zone = stored(zone);
        let on_schedule = on_schedule.clone();
        let schedule = move || {
            let result = zone.with(|zone| {
                let zone = zone.as_ref().ok_or("compose.schedule.zone_unavailable")?;
                value.with_untracked(|input| parse_local(input, zone))
            });
            match result {
                Ok(at) => {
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
                .child(ui::dialog_header(title, close))
                .child(
                    ui::dialog_body()
                        .gap_3()
                        .child(
                            ui::text_field("compose.schedule.local_time", value)
                                .placeholder("compose.schedule.format")
                                .disabled(move || zone_unknown)
                                .auto_focus()
                                .on_edit(move || error.set(None))
                                .on_submit(schedule.clone()),
                        )
                        .child(ui::note(move || {
                            SharedString::from(nsh_core::t!(
                                "compose.schedule.timezone",
                                zone = zone_name
                            ))
                        }))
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
                            .disabled(zone_unknown)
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
