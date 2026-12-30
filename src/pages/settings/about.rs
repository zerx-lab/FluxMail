//! About: the version that runs, where its update stands, whether updates
//! install by themselves, and the anonymous usage report.

use nsh_core::prelude::*;

use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    store::{
        Cloud, RELEASES_URL, Residency, Support, UpdateStatus, Updates, this_version,
        try_use_residency, use_preferences,
    },
    ui::{self, Icon, Standing, UpdateTone, Variant},
};

/// Release notes past this length are cut.
const NOTES_LIMIT: usize = 6000;

/// Standalone hot-swappable about settings surface.
pub(crate) fn about_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_ABOUT, about_settings_view)
}

fn about_settings_view() -> impl IntoElement {
    let version = || nsh_core::t!("update.version", version = this_version());
    let updating =
        try_use_residency().and_then(|residency| Some((residency, residency.updates()?)));
    view()
        .gap_6()
        .child(match updating {
            Some((residency, updates)) => updating_app(residency, updates, version).into_element(),
            None => ui::app_identity(version, None, view()).into_element(),
        })
        .child(use_context::<Cloud>().map(usage_report))
}

fn usage_report(cloud: Cloud) -> AnyElement {
    ui::form_section(
        tr("cloud.usage.title"),
        ui::form().row(ui::switch_row(
            "cloud.usage.switch",
            Some("cloud.usage.about"),
            move || cloud.reports_usage(),
            move |on| cloud.set_reports_usage(on),
        )),
    )
}

/// The app with where its update stands, whether updates install by
/// themselves, and what the next one brings.
fn updating_app(
    residency: Residency,
    updates: Updates,
    version: impl Fn() -> String + 'static,
) -> impl IntoElement {
    let prefs = use_preferences();
    let standing = computed(move || standing(updates));
    let supported = move || updates.support() != Support::None;
    let notes = move || {
        let release = updates.ready().or_else(|| match updates.status() {
            UpdateStatus::Available(release) => Some(release),
            _ => None,
        });
        release
            .and_then(|release| release.notes)
            .map(|notes| notes.trim().chars().take(NOTES_LIMIT).collect::<String>())
            .unwrap_or_default()
    };
    view()
        .gap_6()
        .child(ui::app_identity(
            version,
            Some(ui::update_standing(standing).into_element()),
            when(supported, move || actions(residency, updates)),
        ))
        .child(when(
            move || updates.support() == Support::Full,
            move || {
                ui::form().row(ui::switch_row(
                    "update.auto",
                    None,
                    move || prefs.auto_update(),
                    move |on| updates.set_automatic(on),
                ))
            },
        ))
        .child(when(
            move || !notes().is_empty(),
            move || ui::form_section(tr("update.notes"), ui::form().row(ui::release_notes(notes))),
        ))
}

/// The one button that takes the update further: looks for a version, or
/// restarts as the one that is ready.
fn actions(residency: Residency, updates: Updates) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(when(
            move || updates.support() == Support::ReadOnly,
            || {
                ui::button(Variant::Ghost, tr("update.open_release")).on_press(|| {
                    spawn(async {
                        let _opened = open_url(RELEASES_URL).await;
                    });
                })
            },
        ))
        .child(
            when(
                move || updates.ready().is_some(),
                move || {
                    ui::button(Variant::Tint, tr("update.restart"))
                        .on_press(move || residency.restart_to_update())
                },
            )
            .otherwise(move || {
                ui::button(Variant::Outline, move || {
                    nsh_core::t!(match updates.status() {
                        UpdateStatus::Checking => "update.checking_short",
                        UpdateStatus::Downloading { .. } => "update.downloading_short",
                        UpdateStatus::Preparing { .. } => "update.preparing_short",
                        _ => "update.check",
                    })
                })
                .busy(move || updates.status().busy())
                .on_press(move || updates.check())
            }),
        )
}

/// Where the update stands (tracked).
fn standing(updates: Updates) -> Standing {
    let quiet = |glyph, words| Standing {
        tone: UpdateTone::Quiet,
        glyph,
        words,
        percent: None,
    };
    match updates.support() {
        Support::None => return quiet(Icon::CircleAlert, nsh_core::t!("update.unsupported")),
        Support::ReadOnly | Support::Full => {}
    }
    match updates.status() {
        UpdateStatus::Idle => match updates.checked() {
            None => quiet(Icon::Clock, nsh_core::t!("update.not_checked")),
            Some(at) => Standing {
                tone: UpdateTone::Good,
                ..quiet(
                    Icon::Check,
                    nsh_core::t!("update.up_to_date", when = ui::list_date(at)),
                )
            },
        },
        UpdateStatus::Checking => quiet(Icon::Refresh, nsh_core::t!("update.checking")),
        UpdateStatus::Downloading { version, percent } => Standing {
            percent,
            ..quiet(
                Icon::Download,
                match percent {
                    Some(percent) => nsh_core::t!(
                        "update.downloading_percent",
                        version = version,
                        percent = percent
                    ),
                    None => nsh_core::t!("update.downloading", version = version),
                },
            )
        },
        UpdateStatus::Preparing { version } => quiet(
            Icon::Download,
            nsh_core::t!("update.preparing", version = version),
        ),
        UpdateStatus::Available(release) => quiet(
            Icon::Download,
            nsh_core::t!("update.available", version = release.version),
        ),
        UpdateStatus::Ready => Standing {
            tone: UpdateTone::Good,
            ..quiet(
                Icon::Download,
                nsh_core::t!(
                    "update.ready",
                    version = updates
                        .ready()
                        .map(|release| release.version)
                        .unwrap_or_default()
                ),
            )
        },
        UpdateStatus::Failed(failure) => Standing {
            tone: UpdateTone::Bad,
            ..quiet(Icon::CircleAlert, failure.text())
        },
    }
}
