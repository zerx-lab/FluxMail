//! About: the app version and self-update from the signed CNB release
//! manifest.

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

use nsh_core::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use nsh_updater::Available;

use crate::{
    extensions::{SurfaceId, ensure_extensions},
    i18n::tr,
    ui,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::{ui::Variant, updates::{self, Failure}};

#[cfg(not(target_arch = "wasm32"))]
const RELEASES_URL: &str = "https://cnb.cool/zerx-lab/FluxMail/-/releases/latest";

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, PartialEq)]
enum State {
    Idle,
    Checking,
    UpToDate,
    Available(Available),
    Downloading(Available),
    Ready(Available, PathBuf),
    Installing,
    Failed(Failure),
}

/// Standalone hot-swappable about settings surface.
pub(super) fn about_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_ABOUT, about_settings_view)
}

#[cfg(not(target_arch = "wasm32"))]
fn about_settings_view() -> impl IntoElement {
    let state = signal(State::Idle);
    let owner = Owner::current();
    let supported = updates::supported();
    let installable = updates::installable();

    let busy = move || {
        matches!(
            state.get(),
            State::Checking | State::Downloading(_) | State::Installing
        )
    };

    let check = move || {
        if busy() || !supported {
            return;
        }
        state.set(State::Checking);
        owner.run(|| {
            spawn(async move {
                let next = match updates::check().await {
                    Ok(Some(available)) => State::Available(available),
                    Ok(None) => State::UpToDate,
                    Err(failure) => State::Failed(failure),
                };
                state.try_set(next);
            });
        });
    };

    let download = move |available: Available| {
        state.set(State::Downloading(available.clone()));
        owner.run(|| {
            spawn(async move {
                let next = match updates::download(&available).await {
                    Ok(path) => State::Ready(available, path),
                    Err(failure) => State::Failed(failure),
                };
                state.try_set(next);
            });
        });
    };

    let install = move |path: PathBuf| {
        state.set(State::Installing);
        owner.run(|| {
            spawn(async move {
                match updates::install(&path) {
                    Ok(()) => nsh_core::element::desktop::restart(),
                    Err(failure) => {
                        state.try_set(State::Failed(failure));
                    }
                }
            });
        });
    };

    let status_text = move || match state.get() {
        State::Idle => nsh_core::t!("about.update.idle"),
        State::Checking => nsh_core::t!("about.update.checking"),
        State::UpToDate => nsh_core::t!("about.update.up_to_date"),
        State::Available(available) => {
            nsh_core::t!("about.update.available", version = available.version)
        }
        State::Downloading(_) => nsh_core::t!("about.update.downloading"),
        State::Ready(_, _) => nsh_core::t!("about.update.ready"),
        State::Installing => nsh_core::t!("about.update.installing"),
        State::Failed(failure) => failure_text(&failure),
    };

    let detail_text = move || match state.get() {
        State::Failed(failure) => failure.detail().unwrap_or_default().to_owned(),
        _ => String::new(),
    };

    let notes_text = move || match state.get() {
        State::Available(available)
        | State::Downloading(available)
        | State::Ready(available, _) => available
            .notes
            .as_deref()
            .map(|notes| notes.chars().take(6000).collect())
            .unwrap_or_default(),
        _ => String::new(),
    };

    let busy_label = move || match state.get() {
        State::Checking => nsh_core::t!("about.update.checking"),
        State::Installing => nsh_core::t!("about.update.installing"),
        _ => nsh_core::t!("about.update.downloading"),
    };

    let update_row = view()
        .gap_2()
        .child(ui::caption(status_text))
        .child(when(
            move || !detail_text().is_empty(),
            move || ui::note(detail_text),
        ))
        .child(ui::busy_edge(
            move || {
                matches!(
                    state.get(),
                    State::Checking | State::Downloading(_) | State::Installing
                )
            },
            busy_label,
        ))
        .child(
            when(move || !notes_text().is_empty(), move || {
                view()
                    .gap_1()
                    .child(ui::note(tr("about.update.notes")))
                    .child(
                        text(notes_text)
                            .text_sm()
                            .text_pretty()
                            .selectable(true),
                    )
            }),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    ui::button(Variant::Outline, tr("about.update.check"))
                        .disabled(move || {
                            busy()
                                || !supported
                                || matches!(state.get(), State::Available(_) | State::Ready(_, _))
                        })
                        .on_press(check),
                )
                .child(when(
                    move || matches!(state.get(), State::Available(_) | State::Ready(_, _)),
                    move || {
                        ui::button(Variant::Primary, move || match state.get() {
                            State::Available(_) => nsh_core::t!("about.update.download"),
                            State::Ready(_, _) => nsh_core::t!("about.update.install"),
                            _ => String::new(),
                        })
                        .disabled(move || {
                            matches!(state.get(), State::Available(_)) && !installable
                        })
                        .on_press(move || match state.get_untracked() {
                            State::Available(available) => download(available),
                            State::Ready(_, path) => install(path),
                            _ => {}
                        })
                    },
                ))
                .child(when(move || !installable, move || {
                    ui::button(Variant::Ghost, tr("about.update.open_release")).on_press(
                        move || {
                            spawn(async move {
                                let _opened = open_url(RELEASES_URL).await;
                            });
                        },
                    )
                })),
        );

    let version = app_version();
    view().gap_6().child(ui::form_section(
        tr("about.title"),
        ui::form()
            .row(
                ui::setting(tr("about.version"))
                    .field(text(version).text_sm().tabular_nums()),
            )
            .row(update_row)
            .footer(move || {
                if !supported {
                    nsh_core::t!("about.update.unavailable")
                } else if !installable {
                    nsh_core::t!("about.update.read_only")
                } else {
                    nsh_core::t!("about.update.hint")
                }
            }),
    ))
}

#[cfg(target_arch = "wasm32")]
fn about_settings_view() -> impl IntoElement {
    view().gap_6().child(ui::form_section(
        tr("about.title"),
        ui::form().row(
            ui::setting(tr("about.version")).field(text(app_version()).text_sm().tabular_nums()),
        ),
    ))
}

#[cfg(not(target_arch = "wasm32"))]
fn failure_text(failure: &Failure) -> String {
    match failure {
        Failure::Unavailable => nsh_core::t!("about.error.unavailable"),
        Failure::Config(_) => nsh_core::t!("about.error.config"),
        Failure::Network(_) => nsh_core::t!("about.error.network"),
        Failure::Manifest(_) => nsh_core::t!("about.error.manifest"),
        Failure::Download(_) => nsh_core::t!("about.error.download"),
        Failure::Install(_) => nsh_core::t!("about.error.install"),
        Failure::Storage(_) => nsh_core::t!("about.error.storage"),
    }
}

fn app_version() -> String {
    let info = app_info();
    let version = info
        .as_ref()
        .and_then(|info| info.version.clone())
        .unwrap_or_else(|| {
            serde_json::from_str::<serde_json::Value>(include_str!("../../../nsh.json"))
                .ok()
                .and_then(|json| {
                    json.get("version")
                        .and_then(|version| version.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_default()
        });
    let build = info.as_ref().and_then(|info| info.build);
    match (version.is_empty(), build) {
        (false, Some(build)) => format!("v{version} ({build})"),
        (false, None) => format!("v{version}"),
        (true, _) => String::new(),
    }
}
