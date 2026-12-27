//! Finding a correspondent's key: OpenPGP keys their provider or a
//! keyserver publishes, and S/MIME certificates in the directories.

use fluxmail_proto::{DirectoryEntry, DiscoveredCertificate, DiscoveredKey, EmailAddress};
use nsh_core::prelude::*;

use super::{Scope, Work, commit, grouped, quiet, row_button};
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, ButtonSize, Variant},
};

/// What one search found.
#[derive(Clone, PartialEq)]
struct Found {
    /// The address asked for; `None` when a name was.
    address: Option<EmailAddress>,
    keys: Vec<DiscoveredKey>,
    people: Vec<DirectoryEntry>,
    /// The sources that gave no answer, by what is said of each.
    failed: Vec<(&'static str, Message)>,
}

/// The certificates the directories hold for one address, to choose from.
#[derive(Clone, PartialEq)]
struct Offer {
    address: String,
    certificates: Vec<DiscoveredCertificate>,
}

pub(super) fn sheet(scope: Scope) -> impl IntoElement {
    let work = Work::new(scope.store);
    let query = signal(String::new());
    let found = signal(None::<Found>);
    let offer = signal(None::<Offer>);
    let find = move || {
        let text = query.get_untracked().trim().to_owned();
        let directories = has_directories(scope);
        let address = match EmailAddress::parse(&text) {
            Ok(address) => Some(address),
            // A name can only be looked up in a directory.
            Err(_) if directories && !text.is_empty() && !text.contains('@') => None,
            Err(error) => return work.refuse(Message::Address(error)),
        };
        let store = scope.store;
        found.set(None);
        offer.set(None);
        work.run(
            async move {
                // One source that does not answer hides neither the other's
                // results nor that it did not answer.
                let mut failed = Vec::new();
                let people = if directories {
                    store
                        .search_directories(text)
                        .await
                        .unwrap_or_else(|error| {
                            failed.push(("security.find.directories_failed", error));
                            Vec::new()
                        })
                } else {
                    Vec::new()
                };
                let keys = match address.clone() {
                    Some(address) => store.discover_keys(address).await.unwrap_or_else(|error| {
                        failed.push(("security.find.keys_failed", error));
                        Vec::new()
                    }),
                    None => Vec::new(),
                };
                Ok(Found {
                    address,
                    keys,
                    people,
                    failed,
                })
            },
            move |result| found.set(Some(result)),
        );
    };
    super::sheet(
        scope,
        work,
        ui::DIALOG_WIDTH,
        tr("security.find.title"),
        move || scope.close(),
        move || {
            view()
                .gap_4()
                .child(ui::note(move || {
                    nsh_core::t!(if has_directories(scope) {
                        "security.find.hint_directories"
                    } else {
                        "security.find.hint"
                    })
                }))
                .child(
                    ui::text_field("security.find.query", query)
                        .email()
                        .auto_focus()
                        .disabled(work.locks())
                        .on_submit(find),
                )
                .child(dynamic(move || {
                    found.get().map(|result| {
                        untracked(|| ui::cross_fade(results(scope, work, result, offer, find)))
                    })
                }))
                .child(dynamic(move || {
                    offer
                        .get()
                        .map(|offer| untracked(|| ui::cross_fade(offered(scope, work, offer))))
                }))
                .into_element()
        },
        move || {
            vec![
                quiet("common.close", move || scope.close()),
                commit(work, "security.find.action", find),
            ]
        },
    )
}

fn has_directories(scope: Scope) -> bool {
    scope
        .directories
        .ready(|directories| !directories.is_empty())
        .unwrap_or(false)
}

fn results(
    scope: Scope,
    work: Work,
    found: Found,
    offer: Signal<Option<Offer>>,
    find: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let store = scope.store;
    let Found {
        address,
        keys,
        people,
        failed,
    } = found;
    let nothing = keys.is_empty() && people.is_empty() && failed.is_empty();
    let look = move |address: String| {
        offer.set(None);
        work.run(
            {
                let address = address.clone();
                async move {
                    let certificates = store.discover_certificates(address).await?;
                    if certificates.is_empty() {
                        return Err(Message::Label("security.find.no_certificate"));
                    }
                    Ok(certificates)
                }
            },
            move |certificates| {
                offer.set(Some(Offer {
                    address,
                    certificates,
                }));
            },
        );
    };
    // The address itself, when no directory entry already offers it.
    let certificate = address
        .as_ref()
        .filter(|address| {
            untracked(|| has_directories(scope))
                && !people
                    .iter()
                    .any(|entry| entry.address == address.as_str().to_lowercase())
        })
        .map(|address| address.as_str().to_owned());
    view()
        .gap_4()
        .child(nothing.then(|| ui::empty_state("security.find.empty", "security.find.empty_hint")))
        .child((!failed.is_empty()).then(|| {
            view()
                .gap_2()
                .items_start()
                .children(failed.into_iter().map(|(source, error)| {
                    ui::inline_error(move || nsh_core::t!(source, detail = error.text()))
                }))
                .child(
                    ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("common.retry"))
                        .disabled(work.busy)
                        .on_press(find),
                )
        }))
        .child(address.filter(|_| !keys.is_empty()).map(|address| {
            view()
                .gap_2()
                .child(ui::note(tr("security.find.check")))
                .children(
                    keys.into_iter()
                        .map(|key| key_result(scope, work, address.clone(), key))
                        .collect::<Vec<_>>(),
                )
        }))
        .child((!people.is_empty()).then(|| {
            view()
                .gap_2()
                .child(ui::caption(tr("security.find.people")))
                .children(
                    people
                        .into_iter()
                        .map(|entry| {
                            let title = if entry.name.is_empty() {
                                entry.address.clone()
                            } else {
                                entry.name
                            };
                            let detail = entry.address.clone();
                            let name = entry.address.clone();
                            let address = entry.address;
                            ui::entry_row(
                                move || title.clone(),
                                move || detail.clone(),
                                row_button(
                                    "security.find.certificate",
                                    move || name.clone(),
                                    move || look(address.clone()),
                                )
                                .disabled(work.busy),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
        }))
        .child(certificate.map(|address| {
            ui::button(Variant::Outline, tr("security.find.certificate"))
                .self_start()
                .disabled(work.busy)
                .on_press(move || look(address.clone()))
        }))
}

/// The certificates found for one address, each added only by its own button.
fn offered(scope: Scope, work: Work, offer: Offer) -> impl IntoElement {
    let store = scope.store;
    let Offer {
        address,
        certificates,
    } = offer;
    let heading = address.clone();
    view()
        .gap_4()
        .child(ui::caption(move || {
            nsh_core::t!("security.find.certificates_for", address = heading)
        }))
        .children(certificates.into_iter().map(|certificate| {
            let facts = ui::discovered_certificate(&certificate);
            let DiscoveredCertificate {
                fingerprint,
                subject,
                ..
            } = certificate;
            let address = address.clone();
            let known = fingerprint.clone();
            let added = computed(move || {
                scope
                    .keys
                    .ready(|keys| keys.iter().any(|key| key.fingerprint == known))
                    .unwrap_or(false)
            });
            view().gap_2().child(facts).child(dynamic(move || {
                if added.get() {
                    return ui::list_status(tr("security.find.added"), || false).into_element();
                }
                let (name, address, fingerprint) =
                    (subject.clone(), address.clone(), fingerprint.clone());
                row_button(
                    "security.find.add_certificate",
                    move || name.clone(),
                    move || {
                        let (address, fingerprint) = (address.clone(), fingerprint.clone());
                        work.run_notice("security.find.certificate_done", async move {
                            store
                                .import_discovered_certificate(address, fingerprint)
                                .await
                        });
                    },
                )
                .self_start()
                .disabled(work.busy)
                .into_element()
            }))
        }))
}

fn key_result(
    scope: Scope,
    work: Work,
    address: EmailAddress,
    key: DiscoveredKey,
) -> impl IntoElement {
    let store = scope.store;
    let DiscoveredKey {
        fingerprint,
        names,
        addresses,
        created,
        held,
        ..
    } = key;
    let title = if names.is_empty() {
        addresses.join(", ")
    } else {
        names.join(", ")
    };
    let name = title.clone();
    let shown = grouped(&fingerprint);
    let known = fingerprint.clone();
    let added = computed(move || {
        scope
            .keys
            .ready(|keys| keys.iter().any(|key| key.fingerprint == known))
            .unwrap_or(held)
    });
    view()
        .gap_1()
        .child(ui::entry_row(
            move || title.clone(),
            move || nsh_core::t!("security.find.created", date = ui::full_date(created)),
            dynamic(move || {
                if added.get() {
                    return ui::list_status(tr("security.find.added"), || false).into_element();
                }
                let name = name.clone();
                let address = address.clone();
                let fingerprint = fingerprint.clone();
                row_button(
                    "security.find.add",
                    move || name.clone(),
                    move || {
                        let address = address.clone();
                        let fingerprint = fingerprint.clone();
                        work.run_notice("security.find.add_done", async move {
                            store.import_discovered_key(address, fingerprint).await
                        });
                    },
                )
                .disabled(work.busy)
                .into_element()
            }),
        ))
        .child(ui::code_block(move || shown.clone()))
}
