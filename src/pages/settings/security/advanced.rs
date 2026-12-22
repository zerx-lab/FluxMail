//! The expert half of the section, folded away: automatic encryption,
//! revocation checks, keyservers, certificate authorities and directories.

use fluxmail_proto::{
    AccountId, AutocryptPreference, CertificateInfo, Directory, Keyserver, KeyserverProtocol,
    RevocationPolicy, TrustedCertificate,
};
use nsh_core::prelude::*;

use super::{Scope, Sheet, fed, grouped, row_button, transfer::account_picker};
use crate::{
    i18n::tr,
    ui::{self, Icon, Variant},
};

pub(super) fn content(scope: Scope) -> impl IntoElement {
    let open = signal(false);
    view()
        .gap_4()
        .child(
            ui::disclosure_button(
                tr("security.advanced.title"),
                tr("security.advanced.hint"),
                move || open.get(),
            )
            .on_press(move || open.update(|open| *open = !*open)),
        )
        .child(when(open, move || {
            ui::cross_fade(
                view()
                    .gap_6()
                    .child(ui::section(
                        tr("security.autocrypt.title"),
                        automatic_encryption(scope),
                    ))
                    .child(ui::section(
                        tr("security.revocation.title"),
                        revocation(scope),
                    ))
                    .child(ui::section(
                        tr("security.keyservers.title"),
                        keyservers(scope),
                    ))
                    .child(ui::section(
                        tr("security.authorities.title"),
                        authorities(scope),
                    ))
                    .child(ui::section(
                        tr("security.directories.title"),
                        directories(scope),
                    )),
            )
        }))
}

fn add_button(scope: Scope, label: &'static str, sheet: Sheet) -> impl IntoElement {
    ui::icon_label_button(Variant::Outline, Icon::Plus, tr(label))
        .self_start()
        .on_press(move || scope.open(sheet))
}

fn automatic_encryption(scope: Scope) -> impl IntoElement {
    let store = scope.store;
    let picked = signal(None::<AccountId>);
    let account = move || {
        picked
            .get()
            .or_else(|| store.accounts().first().map(|account| account.id))
    };
    let busy = signal(false);
    // The engine announces no change of this preference: it is read again
    // after each one.
    let revision = signal(0_u64);
    let preference = resource(
        move || account().map(|account| (account, revision.get())),
        move |(account, _), _| async move { store.autocrypt_preference(account).await },
    );
    let set = move |mutual: bool| {
        let Some(account) = untracked(account) else {
            return;
        };
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        store.run_operation(async move {
            let result = store
                .set_autocrypt_preference(
                    account,
                    if mutual {
                        AutocryptPreference::Mutual
                    } else {
                        AutocryptPreference::NoPreference
                    },
                )
                .await;
            busy.try_set(false);
            match result {
                Ok(_) => {
                    if let Some(now) = revision.try_get() {
                        revision.try_set(now.wrapping_add(1));
                    }
                }
                Err(message) => store.report("security.failed", message),
            }
        });
    };
    when(
        move || account().is_some(),
        move || {
            view()
                .gap_3()
                .child(account_picker(store, account, move |id| {
                    picked.set(Some(id));
                }))
                .child(
                    when(
                        move || preference.error().is_some(),
                        move || {
                            ui::error_state(
                                "security.load_failed",
                                move || {
                                    preference
                                        .error()
                                        .map(|error| error.text())
                                        .unwrap_or_default()
                                },
                                "common.retry",
                                move || preference.refetch(),
                            )
                        },
                    )
                    .otherwise(move || {
                        ui::switch_row(
                            "security.autocrypt.mutual",
                            Some("security.autocrypt.mutual_hint"),
                            move || {
                                preference.with(|value| value == Some(&AutocryptPreference::Mutual))
                            },
                            set,
                        )
                        .disabled(move || busy.get() || preference.loading())
                    }),
                )
        },
    )
    .otherwise(|| ui::note(tr("security.new.no_account")))
}

fn revocation(scope: Scope) -> impl IntoElement {
    let store = scope.store;
    let policy = store.watch_revocation();
    fed(policy, move || {
        ui::switch_row(
            "security.revocation.check",
            Some("security.revocation.check_hint"),
            move || {
                policy
                    .ready(|policy| *policy == RevocationPolicy::SoftFail)
                    .unwrap_or(false)
            },
            move |on| {
                let policy = if on {
                    RevocationPolicy::SoftFail
                } else {
                    RevocationPolicy::Off
                };
                scope.act(async move { store.set_revocation_policy(policy).await });
            },
        )
        .into_element()
    })
}

pub(super) fn protocol_label(protocol: KeyserverProtocol) -> &'static str {
    match protocol {
        KeyserverProtocol::Vks => "security.keyservers.vks",
        KeyserverProtocol::Hkp => "security.keyservers.hkp",
    }
}

fn keyservers(scope: Scope) -> impl IntoElement {
    let store = scope.store;
    view()
        .gap_3()
        .child(ui::note(tr("security.keyservers.hint")))
        .child(fed(scope.keyservers, move || {
            each(
                move || scope.keyservers.ready(Clone::clone).unwrap_or_default(),
                |server: &Keyserver| server.url.clone(),
                move |server, _| {
                    let url = move || server.with(|server| server.url.clone());
                    ui::entry_row(
                        url,
                        move || nsh_core::t!(protocol_label(server.with(|server| server.protocol))),
                        row_button("security.remove", url, move || {
                            let url = untracked(url);
                            scope.act(async move { store.remove_keyserver(url).await });
                        }),
                    )
                },
            )
            .into_element()
        }))
        .child(when(
            move || scope.keyservers.ready(Vec::is_empty).unwrap_or(false),
            || ui::note(tr("security.keyservers.empty")),
        ))
        .child(add_button(
            scope,
            "security.keyservers.add",
            Sheet::Keyserver,
        ))
}

fn authorities(scope: Scope) -> impl IntoElement {
    let store = scope.store;
    let trust = store.watch_smime_trust();
    view()
        .gap_3()
        .child(ui::note(tr("security.authorities.hint")))
        .child(fed(trust, move || {
            view()
                .child(each(
                    move || {
                        trust
                            .ready(|trust| trust.authorities.clone())
                            .unwrap_or_default()
                    },
                    |authority: &CertificateInfo| authority.sha256.clone(),
                    move |authority, _| {
                        let name = move || authority.with(|info| info.subject.clone());
                        // The rows are keyed by it, so it never changes.
                        let sha256 = authority.with_untracked(|info| ui::fingerprint(&info.sha256));
                        view()
                            .pb_2()
                            .child(ui::entry_row(
                                name,
                                move || {
                                    nsh_core::t!(
                                        "security.key.until",
                                        date = ui::full_date(authority.with(|info| info.not_after))
                                    )
                                },
                                row_button("security.remove", name, move || {
                                    let sha256 =
                                        authority.with_untracked(|info| info.sha256.clone());
                                    scope.confirm(
                                        nsh_core::t!(
                                            "security.authorities.confirm",
                                            name = untracked(name)
                                        ),
                                        "security.authorities.confirm_detail",
                                        "security.remove",
                                        move || {
                                            scope.act(async move {
                                                store.remove_smime_authority(sha256).await
                                            });
                                        },
                                    );
                                }),
                            ))
                            .child(sha256)
                    },
                ))
                .child(each(
                    move || {
                        trust
                            .ready(|trust| trust.certificates.clone())
                            .unwrap_or_default()
                    },
                    |entry: &TrustedCertificate| (entry.fingerprint.clone(), entry.address.clone()),
                    move |entry, _| {
                        let address = move || entry.with(|entry| entry.address.clone());
                        ui::entry_row(
                            address,
                            move || entry.with(|entry| grouped(&entry.fingerprint)),
                            row_button("security.accept.remove", address, move || {
                                let TrustedCertificate {
                                    fingerprint,
                                    address,
                                } = entry.get_untracked();
                                scope.act(async move {
                                    store.set_smime_trusted(fingerprint, address, false).await
                                });
                            }),
                        )
                    },
                ))
                .into_element()
        }))
        .child(when(
            move || {
                trust
                    .ready(|trust| trust.authorities.is_empty() && trust.certificates.is_empty())
                    .unwrap_or(false)
            },
            || ui::note(tr("security.authorities.empty")),
        ))
        .child(add_button(
            scope,
            "security.authorities.add",
            Sheet::Authority,
        ))
}

fn directories(scope: Scope) -> impl IntoElement {
    let store = scope.store;
    view()
        .gap_3()
        .child(ui::note(tr("security.directories.hint")))
        .child(fed(scope.directories, move || {
            each(
                move || scope.directories.ready(Clone::clone).unwrap_or_default(),
                |directory: &Directory| directory.id,
                move |directory, _| {
                    let id = directory.with_untracked(|directory| directory.id);
                    let name = move || directory.with(|directory| directory.name.clone());
                    ui::entry_row(
                        name,
                        move || {
                            directory
                                .with(|directory| format!("{}:{}", directory.host, directory.port))
                        },
                        row_button("security.remove", name, move || {
                            scope.confirm(
                                nsh_core::t!(
                                    "security.directories.confirm",
                                    name = untracked(name)
                                ),
                                "security.directories.confirm_detail",
                                "security.remove",
                                move || {
                                    scope.act(async move { store.remove_directory(id).await });
                                },
                            );
                        }),
                    )
                },
            )
            .into_element()
        }))
        .child(when(
            move || scope.directories.ready(Vec::is_empty).unwrap_or(false),
            || ui::note(tr("security.directories.empty")),
        ))
        .child(add_button(
            scope,
            "security.directories.add",
            Sheet::Directory,
        ))
}
