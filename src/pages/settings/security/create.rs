//! Adding a key: a new one, whose defaults suit almost everyone, or one
//! from a file or pasted text.

use fluxmail_proto::{
    AccountId, CryptoScheme, IdentityId, KeyAlgorithm, KeyGeneration, OpenPgpVersion,
};
use nsh_core::prelude::*;

use super::{NewPassphrase, Scope, Work, commit, detail, entered, files, quiet, select};
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, Icon, Variant},
};

/// Whom a new key is for.
type Target = (AccountId, Option<IdentityId>);

#[derive(Clone, Copy)]
struct Draft {
    scope: Scope,
    work: Work,
    import: Signal<bool>,
    target: Signal<Option<Target>>,
    scheme: Signal<CryptoScheme>,
    algorithm: Signal<Option<KeyAlgorithm>>,
    days: Signal<Option<u32>>,
    modern: Signal<bool>,
    protect: Signal<bool>,
    new: NewPassphrase,
    more: Signal<bool>,
    account: Signal<Option<AccountId>>,
    pasted: Signal<String>,
    file: Signal<Option<files::Picked>>,
    passphrase: Signal<String>,
}

pub(super) fn sheet(scope: Scope, import: bool) -> impl IntoElement {
    let store = scope.store;
    let draft = Draft {
        scope,
        work: Work::new(store),
        import: signal(import),
        target: signal(None),
        scheme: signal(CryptoScheme::OpenPgp),
        algorithm: signal(None),
        days: signal(None),
        modern: signal(false),
        protect: signal(false),
        new: NewPassphrase::new(),
        more: signal(false),
        account: signal(None),
        pasted: signal(String::new()),
        file: signal(None),
        passphrase: signal(String::new()),
    };
    draft.work.secrets.guard(move || {
        batch(|| {
            draft.new.clear();
            draft.passphrase.try_set(String::new());
            draft.pasted.try_set(String::new());
            draft.file.try_set(None);
        });
    });
    scope.hold(move || draft.typed());
    let identities = resource(
        move || {
            Some(
                store
                    .accounts()
                    .iter()
                    .map(|account| account.id)
                    .collect::<Vec<_>>(),
            )
        },
        move |_, _| async move { store.identities().await },
    );
    // An account's own address stands in until its identities are here.
    let targets = computed(move || {
        let mut targets: Vec<(Target, String)> = Vec::new();
        for account in store.accounts() {
            let mut own = identities.with(|identities| {
                identities
                    .map(|identities| {
                        identities
                            .iter()
                            .filter(|identity| identity.account == account.id)
                            .map(|identity| {
                                (
                                    !identity.is_default,
                                    (account.id, Some(identity.id)),
                                    identity.address.as_str().to_owned(),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            });
            own.sort_by_key(|(other, ..)| *other);
            if own.is_empty() {
                targets.push(((account.id, None), account.address.as_str().to_owned()));
            } else {
                targets.extend(
                    own.into_iter()
                        .map(|(_, target, address)| (target, address)),
                );
            }
        }
        targets
    });
    let target = move || {
        draft
            .target
            .get()
            .or_else(|| targets.with(|targets| targets.first().map(|(target, _)| *target)))
    };
    super::sheet(
        scope,
        draft.work,
        tr("security.new.title"),
        move || draft.dismiss(),
        move || {
            view()
                .gap_5()
                .child(ui::choice(
                    "security.new.title",
                    vec![
                        ui::option(false, "security.new.create"),
                        ui::option(true, "security.new.import"),
                    ],
                    move || draft.import.get(),
                    move |import| {
                        draft.work.turn();
                        draft.work.secrets.wipe();
                        draft.import.set(import);
                    },
                ))
                .child(dynamic(move || {
                    let import = draft.import.get();
                    untracked(|| {
                        ui::cross_fade(if import {
                            draft.import_form().into_element()
                        } else {
                            draft
                                .create_form(move || targets.get(), target)
                                .into_element()
                        })
                    })
                }))
                .into_element()
        },
        move || {
            let importing = draft.import.get();
            vec![
                quiet("common.cancel", move || draft.dismiss()),
                if importing {
                    commit(draft.work, "security.new.import_action", move || {
                        draft.import_key();
                    })
                } else {
                    commit(draft.work, "security.new.create_action", move || {
                        draft.create(untracked(target));
                    })
                },
            ]
        },
    )
}

impl Draft {
    /// Whether anything was typed or picked (tracked).
    fn typed(self) -> bool {
        self.new.typed()
            || self.pasted.with(|text| !text.is_empty())
            || self.passphrase.with(|text| !text.is_empty())
            || self.file.with(Option::is_some)
    }

    fn dismiss(self) {
        let typed = untracked(|| self.typed());
        self.scope.leave(typed, move || self.scope.close());
    }

    fn create(self, target: Option<Target>) {
        let Some((account, identity)) = target else {
            return self.work.refuse(Message::Label("security.new.no_account"));
        };
        let passphrase = match self.protect.get_untracked().then(|| self.new.value()) {
            None => None,
            Some(Ok(passphrase)) => Some(passphrase),
            Some(Err(message)) => return self.work.refuse(message),
        };
        let scheme = self.scheme.get_untracked();
        let open_pgp = scheme == CryptoScheme::OpenPgp;
        let options = KeyGeneration {
            identity,
            scheme,
            algorithm: self.algorithm.get_untracked(),
            expires_in_days: self.days.get_untracked().filter(|_| open_pgp),
            passphrase,
            version: if open_pgp && self.modern.get_untracked() {
                OpenPgpVersion::V6
            } else {
                OpenPgpVersion::V4
            },
        };
        let store = self.scope.store;
        self.work.run_telling(
            async move { store.generate_key(account, options).await },
            |()| Some("security.new.done"),
            move |()| self.scope.close(),
        );
    }

    fn import_key(self) {
        let data = self
            .file
            .with_untracked(|file| file.as_ref().map(|file| file.data.clone()))
            .or_else(|| entered(self.pasted).map(String::into_bytes));
        let Some(data) = data else {
            return self.work.refuse(Message::Label("security.import.empty"));
        };
        let store = self.scope.store;
        let account = untracked(|| self.import_account());
        let passphrase = entered(self.passphrase);
        self.work.run_telling(
            async move { store.import_key(account, data, passphrase).await },
            |()| Some("security.import.done"),
            move |()| self.scope.close(),
        );
    }

    fn import_account(self) -> Option<AccountId> {
        self.account.get().or_else(|| {
            self.scope
                .store
                .accounts()
                .first()
                .map(|account| account.id)
        })
    }

    fn create_form(
        self,
        targets: impl Fn() -> Vec<(Target, String)> + Copy + 'static,
        target: impl Fn() -> Option<Target> + Copy + 'static,
    ) -> impl IntoElement {
        view()
            .gap_4()
            .child(ui::note(tr("security.new.hint")))
            .child(
                when(
                    move || !targets().is_empty(),
                    move || {
                        select("security.new.address", targets, target, move |target| {
                            self.target.set(Some(target));
                        })
                    },
                )
                .otherwise(|| ui::note(tr("security.new.no_account"))),
            )
            .child(
                ui::disclosure_button(
                    tr("security.new.more"),
                    tr("security.new.more_hint"),
                    move || self.more.get(),
                )
                .on_press(move || self.more.update(|open| *open = !*open)),
            )
            .child(when(self.more, move || self.options()))
    }

    fn options(self) -> impl IntoElement {
        let open_pgp = move || self.scheme.get() == CryptoScheme::OpenPgp;
        ui::cross_fade(
            view()
                .gap_4()
                .child(
                    view()
                        .gap_2()
                        .child(ui::caption(tr("security.new.scheme")))
                        .child(ui::choice(
                            "security.new.scheme",
                            vec![
                                ui::option(CryptoScheme::OpenPgp, "security.type.openpgp"),
                                ui::option(CryptoScheme::Smime, "security.type.smime"),
                            ],
                            move || self.scheme.get(),
                            move |scheme| {
                                batch(|| {
                                    self.scheme.set(scheme);
                                    self.algorithm.set(None);
                                });
                            },
                        ))
                        .child(ui::note(move || {
                            nsh_core::t!(if open_pgp() {
                                "security.new.openpgp_hint"
                            } else {
                                "security.new.smime_hint"
                            })
                        })),
                )
                .child(select(
                    "security.new.algorithm",
                    move || algorithms(self.scheme.get()),
                    move || Some(self.algorithm.get()),
                    move |algorithm| self.algorithm.set(algorithm),
                ))
                .child(when(open_pgp, move || {
                    view()
                        .gap_4()
                        .child(select(
                            "security.expiry.title",
                            detail::expiry_options,
                            move || Some(self.days.get()),
                            move |days| self.days.set(days),
                        ))
                        .child(ui::switch_row(
                            "security.new.modern",
                            Some("security.new.modern_hint"),
                            move || self.modern.get(),
                            move |on| self.modern.set(on),
                        ))
                }))
                .child(ui::switch_row(
                    "security.new.protect",
                    Some("security.new.protect_hint"),
                    move || self.protect.get(),
                    move |on| {
                        self.protect.set(on);
                        if !on {
                            self.new.clear();
                        }
                    },
                ))
                .child(when(self.protect, move || {
                    self.new.fields("security.passphrase.new")
                })),
        )
    }

    fn import_form(self) -> impl IntoElement {
        let store = self.scope.store;
        view()
            .gap_4()
            .child(ui::note(tr("security.import.hint")))
            .child(
                when(
                    move || self.file.with(Option::is_some),
                    move || {
                        let name = move || {
                            self.file
                                .with(|file| file.as_ref().map(|file| file.name.clone()))
                                .unwrap_or_default()
                        };
                        ui::entry_row(
                            name,
                            tr("security.import.chosen"),
                            super::row_button("security.remove", name, move || {
                                self.file.set(None);
                            }),
                        )
                    },
                )
                .otherwise(move || {
                    view()
                        .gap_3()
                        .child(
                            ui::icon_label_button(
                                Variant::Outline,
                                Icon::File,
                                tr("security.import.choose"),
                            )
                            .self_start()
                            .disabled(self.work.busy)
                            .on_press(move || {
                                self.work.run(files::pick(), move |picked| {
                                    if picked.is_some() {
                                        self.file.set(picked);
                                    }
                                });
                            }),
                        )
                        .child(
                            ui::text_field("security.import.paste", self.pasted)
                                .code()
                                .multiline(),
                        )
                }),
            )
            .child(
                view()
                    .gap_1()
                    .child(
                        ui::text_field("security.import.passphrase", self.passphrase)
                            .masked()
                            .optional(),
                    )
                    .child(ui::note(tr("security.import.passphrase_hint"))),
            )
            .child(when(
                move || store.accounts().len() > 1,
                move || {
                    select(
                        "security.import.account",
                        move || {
                            store
                                .accounts()
                                .into_iter()
                                .map(|account| (account.id, account.address.as_str().to_owned()))
                                .collect()
                        },
                        move || self.import_account(),
                        move |account| self.account.set(Some(account)),
                    )
                },
            ))
    }
}

/// What the engine can make for `scheme`; `None` is its own choice.
fn algorithms(scheme: CryptoScheme) -> Vec<(Option<KeyAlgorithm>, String)> {
    let mut options = vec![(None, nsh_core::t!("security.algorithm.recommended"))];
    let named = [
        (KeyAlgorithm::Curve25519, "Curve25519"),
        (KeyAlgorithm::Rsa3072, "RSA 3072"),
        (KeyAlgorithm::Rsa4096, "RSA 4096"),
        (KeyAlgorithm::P256, "NIST P-256"),
        (KeyAlgorithm::P384, "NIST P-384"),
        (KeyAlgorithm::P521, "NIST P-521"),
    ];
    options.extend(
        named
            .into_iter()
            .filter(|(algorithm, _)| {
                scheme == CryptoScheme::OpenPgp || *algorithm != KeyAlgorithm::Curve25519
            })
            .map(|(algorithm, name)| (Some(algorithm), name.to_owned())),
    );
    options
}
