//! Looks up the keys of the recipients a message cannot be encrypted to yet.
//! Opening it is the consent to ask: the addresses go to the directories and
//! keyservers the person set up.

use fluxmail_proto::{CryptoScheme, DiscoveredCertificate, DiscoveredKey, EmailAddress, KeyOrigin};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, ButtonSize, Icon, IconSize, ModalPlacement, Variant},
};

use super::security::{Security, scheme_name};

#[derive(Clone, PartialEq)]
enum Lookup {
    Searching,
    Found(Found),
    Nothing,
    Failed(Message),
    /// Keeping the one with this fingerprint.
    Keeping(Found, String),
    Kept,
}

/// What there is to choose from. Nothing is kept before the person has seen
/// its fingerprint.
#[derive(Clone, PartialEq)]
enum Found {
    Keys(Vec<DiscoveredKey>),
    Certificates(Vec<DiscoveredCertificate>),
}

pub(super) fn dialog<E: Fn() + Copy + 'static>(security: Security<E>) -> impl IntoElement {
    let open = security.lookup;
    let store = security.store();
    dynamic(move || {
        let scheme = open.get()?;
        Some(untracked(move || {
            let people = security.missing(scheme);
            let close = move || open.set(None);
            let title = move || nsh_core::t!("compose.keys.title", scheme = scheme_name(scheme));
            let placement = if ui::is_cramped() {
                ModalPlacement::Fill
            } else {
                ModalPlacement::Center
            };
            let fill = placement == ModalPlacement::Fill;
            ui::modal(
                title,
                px(560.0),
                placement,
                close,
                view()
                    .when(fill, |body| body.flex_1())
                    .child(ui::dialog_header(title, close))
                    .child(
                        scroll()
                            .when(fill, |body| body.flex_1().min_h(px(0.0)))
                            .when(!fill, |body| {
                                body.max_h(move || px(window().height.0 * 0.6))
                            })
                            .child(
                                ui::dialog_body()
                                    .gap_4()
                                    .child(ui::note(tr("compose.keys.hint")))
                                    .children(
                                        people
                                            .into_iter()
                                            .map(|address| person(store, scheme, address)),
                                    ),
                            ),
                    )
                    .child(ui::dialog_footer(
                        view().flex_row().justify_end().flex_1().child(
                            ui::sized_button(
                                Variant::Primary,
                                ButtonSize::Md,
                                tr("compose.keys.done"),
                            )
                            .on_press(close),
                        ),
                    )),
            )
            .into_element()
        }))
    })
}

/// One recipient and what the lookup found for them.
fn person(store: Store, scheme: CryptoScheme, address: String) -> AnyElement {
    let state = signal(Lookup::Searching);
    let address = stored(address);
    // Both run for the store: the button that starts one is gone as soon as
    // the state changes, and a task of its own would go with it.
    let search = move || {
        state.set(Lookup::Searching);
        let address = address.with(|address| address.clone());
        store.run_operation(async move {
            state.try_set(match look_up(store, scheme, address).await {
                Ok(found) => found,
                Err(error) => Lookup::Failed(error),
            });
        });
    };
    search();
    let keep = move |fingerprint: String| {
        let found = state.with_untracked(|state| match state {
            Lookup::Found(found) => Some(found.clone()),
            _ => None,
        });
        let Some(found) = found else { return };
        state.set(Lookup::Keeping(found, fingerprint.clone()));
        let address = address.with(|address| address.clone());
        store.run_operation(async move {
            let result = match (scheme, EmailAddress::parse(&address)) {
                (CryptoScheme::Smime, _) => {
                    store
                        .import_discovered_certificate(address, fingerprint)
                        .await
                }
                (CryptoScheme::OpenPgp, Ok(address)) => {
                    store.keep_recipient_key(address, fingerprint).await
                }
                (CryptoScheme::OpenPgp, Err(error)) => Err(Message::Address(error)),
            };
            state.try_set(match result {
                Ok(()) => Lookup::Kept,
                Err(error) => Lookup::Failed(error),
            });
        });
    };
    view()
        .gap_2()
        .child(
            text(move || address.with(|address| address.clone()))
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || nsh_base::theme().foreground),
        )
        .child(dynamic(move || {
            Some(match state.get() {
                Lookup::Searching => ui::loading_banner("compose.keys.searching").into_element(),
                Lookup::Nothing => ui::note(tr(match scheme {
                    CryptoScheme::OpenPgp => "compose.keys.none",
                    CryptoScheme::Smime => "compose.keys.none_smime",
                }))
                .into_element(),
                Lookup::Kept => view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::icon(Icon::CheckCircle, IconSize::Sm)
                            .text_color(move || nsh_base::theme().primary),
                    )
                    .child(ui::note(tr(match scheme {
                        CryptoScheme::OpenPgp => "compose.keys.kept",
                        CryptoScheme::Smime => "compose.keys.kept_smime",
                    })))
                    .into_element(),
                Lookup::Failed(error) => view()
                    .gap_2()
                    .items_start()
                    .child(ui::inline_error(move || error.text()))
                    .child(
                        ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("common.retry"))
                            .on_press(search),
                    )
                    .into_element(),
                Lookup::Found(found) => choices(found, None, keep),
                Lookup::Keeping(found, fingerprint) => choices(found, Some(fingerprint), keep),
            })
        }))
        .into_element()
}

fn choices(
    found: Found,
    keeping: Option<String>,
    keep: impl Fn(String) + Copy + 'static,
) -> AnyElement {
    match found {
        Found::Keys(keys) => key_rows(keys, keeping, keep),
        Found::Certificates(certificates) => certificate_rows(certificates, keeping, keep),
    }
}

fn certificate_rows(
    certificates: Vec<DiscoveredCertificate>,
    keeping: Option<String>,
    keep: impl Fn(String) + Copy + 'static,
) -> AnyElement {
    let busy = keeping.is_some();
    view()
        .gap_4()
        .children(certificates.into_iter().map(|certificate| {
            let facts = ui::discovered_certificate(&certificate);
            let fingerprint = certificate.fingerprint;
            let chosen = keeping.as_deref() == Some(fingerprint.as_str());
            view().gap_2().child(facts).child(
                ui::sized_button(
                    Variant::Outline,
                    ButtonSize::Sm,
                    tr("compose.keys.keep_certificate"),
                )
                .self_start()
                .busy(move || chosen)
                .disabled(busy)
                .on_press(move || keep(fingerprint.clone())),
            )
        }))
        .into_element()
}

fn key_rows(
    keys: Vec<DiscoveredKey>,
    keeping: Option<String>,
    keep: impl Fn(String) + Copy + 'static,
) -> AnyElement {
    let busy = keeping.is_some();
    view()
        .gap_3()
        .children(keys.into_iter().map(|key| {
            let source = match key.origin {
                KeyOrigin::Wkd => "compose.keys.from_domain",
                _ => "compose.keys.from_keyserver",
            };
            let chosen = keeping.as_deref() == Some(key.fingerprint.as_str());
            let name = key.names.first().cloned().unwrap_or_default();
            let shown = grouped(&key.fingerprint);
            let fingerprint = key.fingerprint;
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(200.0))
                        .gap_1()
                        .child(
                            text(name)
                                .truncate()
                                .text_sm()
                                .text_color(move || nsh_base::theme().foreground),
                        )
                        .child(
                            text(shown)
                                .text_xs()
                                .text_color(move || nsh_base::theme().muted_foreground),
                        )
                        .child(
                            text(tr(source))
                                .text_xs()
                                .text_color(move || nsh_base::theme().muted_foreground),
                        ),
                )
                .child(
                    ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("compose.keys.keep"))
                        .busy(move || chosen)
                        .disabled(busy)
                        .on_press(move || keep(fingerprint.clone())),
                )
        }))
        .into_element()
}

/// A fingerprint in blocks of four, the way people read one to each other.
fn grouped(fingerprint: &str) -> String {
    let mut shown = String::with_capacity(fingerprint.len() + fingerprint.len() / 4);
    for (at, ch) in fingerprint.chars().enumerate() {
        if at > 0 && at % 4 == 0 {
            shown.push(' ');
        }
        shown.push(ch);
    }
    shown
}

async fn look_up(store: Store, scheme: CryptoScheme, address: String) -> Result<Lookup, Message> {
    match scheme {
        CryptoScheme::OpenPgp => {
            let address = EmailAddress::parse(&address).map_err(Message::Address)?;
            let found = store.published_recipient_keys(address).await?;
            Ok(if found.is_empty() {
                Lookup::Nothing
            } else {
                Lookup::Found(Found::Keys(found))
            })
        }
        CryptoScheme::Smime => {
            let found = store.discover_certificates(address).await?;
            Ok(if found.is_empty() {
                Lookup::Nothing
            } else {
                Lookup::Found(Found::Certificates(found))
            })
        }
    }
}
