//! One key's page: what it is and whether to trust it, and for the
//! person's own keys the tasks that change or hand it out, each a step of
//! the same dialog.

use std::rc::Rc;

use fluxmail_proto::{
    CryptoScheme, EmailAddress, KeyId, KeyInfo, KeyOrigin, KeyPublicationState, KeyPublishTarget,
    KeyRevocationReason, SecretKeyFormat, SmimeTrust, VerificationStatus,
};
use nsh_core::prelude::*;

use super::{
    NewPassphrase, Scope, Work, commit, entered, expiry, fed, files, grouped, owner_name, quiet,
    row_button, scheme_label, select, standing,
};
use crate::{
    i18n::tr,
    store::{Message, security::Feed},
    ui::{self, ButtonSize, Icon, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Task {
    Export,
    Passphrase,
    Expiry,
    Publish,
    Revoke,
}

impl Task {
    fn title(self) -> &'static str {
        match self {
            Self::Export => "security.export.title",
            Self::Passphrase => "security.passphrase.title",
            Self::Expiry => "security.expiry.title",
            Self::Publish => "security.publish.title",
            Self::Revoke => "security.revoke.title",
        }
    }
}

#[derive(Clone, Copy)]
struct Page {
    scope: Scope,
    work: Work,
    id: KeyId,
    key: Memo<Option<Rc<KeyInfo>>>,
    trust: Feed<SmimeTrust>,
    task: Signal<Option<Task>>,
    /// The passphrase the key has now.
    current: Signal<String>,
    new: NewPassphrase,
    days: Signal<Option<u32>>,
    reason: Signal<KeyRevocationReason>,
    description: Signal<String>,
}

pub(super) fn sheet(scope: Scope, id: KeyId) -> impl IntoElement {
    let key = computed(move || {
        scope
            .keys
            .ready(|keys| keys.iter().find(|key| key.id == id).cloned())
            .flatten()
    });
    let page = Page {
        scope,
        work: Work::new(scope.store),
        id,
        key,
        trust: scope.store.watch_smime_trust(),
        task: signal(None),
        current: signal(String::new()),
        new: NewPassphrase::new(),
        days: signal(Some(730)),
        reason: signal(KeyRevocationReason::Unspecified),
        description: signal(String::new()),
    };
    page.work.secrets.guard(move || page.wipe());
    scope.hold(move || page.typed());
    // Removed, here or by another window: nothing is left to show.
    effect(move || {
        if scope
            .keys
            .ready(|keys| keys.iter().all(|key| key.id != id))
            .unwrap_or(false)
        {
            scope.close();
        }
    });
    super::sheet(
        scope,
        page.work,
        ui::FORM_DIALOG_WIDTH,
        move || match page.task.get() {
            Some(task) => nsh_core::t!(task.title()),
            None => page.read(owner_name),
        },
        move || page.dismiss(),
        move || {
            let task = page.task.get();
            untracked(|| match task {
                None => ui::cross_fade(overview(page)).into_element(),
                Some(task) => ui::slide(step(page, task), ui::SLIDE_LG).into_element(),
            })
        },
        move || page.actions(),
    )
}

fn step(page: Page, task: Task) -> AnyElement {
    match task {
        Task::Export => export(page).into_element(),
        Task::Passphrase => passphrase(page).into_element(),
        Task::Expiry => expiration(page).into_element(),
        Task::Publish => publish(page).into_element(),
        Task::Revoke => revoke(page).into_element(),
    }
}

impl Page {
    /// Reads the key (tracked); empty once it is gone.
    fn read(self, part: fn(&KeyInfo) -> String) -> String {
        self.key
            .with(|key| key.as_ref().map(|key| part(key)).unwrap_or_default())
    }

    fn is(self, test: fn(&KeyInfo) -> bool) -> bool {
        self.key
            .with(|key| key.as_ref().is_some_and(|key| test(key)))
    }

    fn open(self, task: Task) {
        self.work.turn();
        self.wipe();
        self.task.set(Some(task));
    }

    /// Whether anything was typed (tracked).
    fn typed(self) -> bool {
        self.current.with(|text| !text.is_empty())
            || self.new.typed()
            || self.description.with(|text| !text.is_empty())
    }

    fn wipe(self) {
        batch(|| {
            self.current.try_set(String::new());
            self.new.clear();
        });
    }

    fn forget(self) {
        self.wipe();
        self.description.set(String::new());
    }

    /// Escape and the close button leave a step first, then the page.
    fn dismiss(self) {
        self.scope.leave(untracked(|| self.typed()), move || {
            if self.task.get_untracked().is_some() {
                self.forget();
                self.work.turn();
                self.task.set(None);
            } else {
                self.scope.close();
            }
        });
    }

    fn actions(self) -> Vec<AnyElement> {
        let Some(task) = self.task.get() else {
            return Vec::new();
        };
        let mut actions = vec![quiet("nav.back", move || self.dismiss())];
        match task {
            Task::Passphrase => actions.push(commit(
                self.work,
                if self.is(|key| key.protected) {
                    "security.passphrase.change"
                } else {
                    "security.passphrase.set"
                },
                move || self.set_passphrase(),
            )),
            Task::Expiry => actions.push(commit(self.work, "security.expiry.apply", move || {
                let store = self.scope.store;
                let (id, days) = (self.id, self.days.get_untracked());
                let passphrase = entered(self.current);
                self.work.run_telling(
                    async move {
                        store.unlock_for(id, passphrase).await?;
                        store.set_key_expiry(id, days).await
                    },
                    |()| Some("security.expiry.done"),
                    move |()| {
                        self.forget();
                        self.task.set(None);
                    },
                );
            })),
            Task::Revoke if !self.is(|key| key.revoked) => actions.push(
                ui::button(Variant::Danger, tr("security.revoke.action"))
                    .disabled(self.work.busy)
                    .busy(self.work.busy)
                    .on_press(move || self.revoke())
                    .into_element(),
            ),
            Task::Export | Task::Publish | Task::Revoke => {}
        }
        actions
    }

    fn set_passphrase(self) {
        match self.new.value() {
            Err(message) => self.work.refuse(message),
            Ok(new) => self.change_passphrase(Some(new), "security.passphrase.saved"),
        }
    }

    fn change_passphrase(self, new: Option<String>, notice: &'static str) {
        let store = self.scope.store;
        let current = entered(self.current);
        let id = self.id;
        self.work.run_telling(
            async move { store.change_key_passphrase(id, current, new).await },
            move |()| Some(notice),
            move |()| self.forget(),
        );
    }

    fn revoke(self) {
        self.scope.confirm(
            nsh_core::t!("security.revoke.confirm", name = self.read(owner_name)),
            "security.revoke.confirm_detail",
            "security.revoke.action",
            move || {
                let store = self.scope.store;
                let id = self.id;
                let reason = self.reason.get_untracked();
                let description = self.description.get_untracked().trim().to_owned();
                let passphrase = entered(self.current);
                self.work.run_telling(
                    async move {
                        store.unlock_for(id, passphrase).await?;
                        store.revoke_key(id, reason, description).await
                    },
                    |()| Some("security.revoke.done"),
                    move |()| self.forget(),
                );
            },
        );
    }

    fn remove(self) {
        let own = untracked(|| self.is(|key| key.secret));
        self.scope.confirm(
            nsh_core::t!(
                "security.remove.confirm",
                name = untracked(|| self.read(owner_name))
            ),
            if own {
                "security.remove.own_detail"
            } else {
                "security.remove.contact_detail"
            },
            "security.remove.action",
            move || {
                let store = self.scope.store;
                let id = self.id;
                self.work
                    .run(async move { store.remove_key(id).await }, move |()| {
                        self.scope.close();
                    });
            },
        );
    }

    /// The row that opens a protected key for the step at hand.
    fn unlock_field(self) -> impl IntoElement {
        ui::text_field("security.passphrase.current", self.current)
            .masked()
            .placeholder("security.passphrase.unlock_hint")
            .disabled(self.work.locks())
            .inline()
    }

    /// What `content` makes of a form that starts with the
    /// [`unlock_field`](Self::unlock_field) while the key is protected.
    fn unlocking<E: IntoElement + 'static>(
        self,
        content: impl Fn(ui::Form) -> E + 'static,
    ) -> impl IntoElement {
        let protected = computed(move || self.is(|key| key.protected));
        dynamic(move || {
            let protected = protected.get();
            untracked(|| {
                let form = ui::form();
                content(if protected {
                    form.row(self.unlock_field())
                } else {
                    form
                })
            })
        })
    }

    /// Hands out a text the engine makes: copied, and saved as `filename`
    /// where the platform has a save dialog.
    fn hand_out<F>(
        self,
        filename: &'static str,
        make: impl Fn() -> F + Copy + 'static,
    ) -> impl IntoElement
    where
        F: Future<Output = Result<String, Message>> + 'static,
    {
        view()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .child(
                ui::icon_label_button(Variant::Outline, Icon::Copy, tr("security.copy"))
                    .disabled(self.work.busy)
                    .on_press(move || {
                        let text = make();
                        self.work.run_notice("security.copied", async move {
                            files::copy(text.await?).await
                        });
                    }),
            )
            .child(files::can_save().then(|| {
                ui::icon_label_button(Variant::Outline, Icon::Download, tr("security.save"))
                    .disabled(self.work.busy)
                    .on_press(move || {
                        let text = make();
                        self.work.run_telling(
                            async move {
                                files::save(filename.to_owned(), text.await?.into_bytes()).await
                            },
                            |saved| saved.then_some("security.saved"),
                            |_| {},
                        );
                    })
            }))
    }
}

fn overview(page: Page) -> impl IntoElement {
    let store = page.scope.store;
    let fact = move |label: &'static str, value: fn(&KeyInfo) -> String| {
        ui::fact_row(tr(label), move || page.read(value))
    };
    let account = move || {
        page.key
            .with(|key| key.as_ref().and_then(|key| key.account))
            .and_then(|id| {
                store
                    .accounts()
                    .into_iter()
                    .find(|account| account.id == id)
            })
            .map(|account| account.address.as_str().to_owned())
    };
    view()
        .gap_6()
        .child(ui::section(
            tr("security.key.details"),
            view()
                .gap_2()
                .child(when(
                    move || page.is(|key| !key.names.is_empty()),
                    move || fact("security.key.name", |key| key.names.join(", ")),
                ))
                .child(fact("security.key.type", |key| {
                    nsh_core::t!(scheme_label(key.scheme))
                }))
                .child(fact("security.key.state", |key| {
                    nsh_core::t!(standing(key).0)
                }))
                .child(fact("security.key.created", |key| {
                    ui::full_date(key.created)
                }))
                .child(when(
                    move || page.is(|key| !key.pending),
                    move || fact("security.key.expires", expiry),
                ))
                .child(fact("security.key.origin", |key| {
                    nsh_core::t!(origin_label(key.origin))
                }))
                .child(when(
                    move || account().is_some(),
                    move || {
                        ui::fact_row(tr("security.key.account"), move || {
                            account().unwrap_or_default()
                        })
                    },
                )),
        ))
        .child(when(
            move || page.is(|key| !key.pending),
            move || fingerprint(page),
        ))
        .child(when(
            move || page.is(|key| key.pending),
            move || request(page),
        ))
        .child(when(
            move || page.is(|key| !key.secret && key.scheme == CryptoScheme::Smime),
            move || trusted_senders(page),
        ))
        .child(ui::group(tasks(page)))
}

fn fingerprint(page: Page) -> impl IntoElement {
    view()
        .gap_3()
        .child(ui::section(
            tr("security.key.fingerprint"),
            view()
                .gap_3()
                .child(ui::code_block(move || {
                    page.read(|key| grouped(&key.fingerprint))
                }))
                .child(
                    ui::sized_icon_label_button(
                        Variant::Ghost,
                        ButtonSize::Sm,
                        Icon::Copy,
                        tr("security.key.copy_fingerprint"),
                    )
                    .self_start()
                    .on_press(move || {
                        let text = untracked(|| page.read(|key| grouped(&key.fingerprint)));
                        page.work.run_notice("security.copied", files::copy(text));
                    }),
                ),
        ))
        .child(when(
            move || page.is(|key| !key.secret),
            move || {
                ui::form().row(
                    ui::switch_row(
                        "security.key.verified",
                        Some("security.key.verified_hint"),
                        move || page.is(|key| key.verification.is_verified()),
                        move |verified| {
                            let store = page.scope.store;
                            let fingerprint =
                                untracked(|| page.read(|key| key.fingerprint.clone()));
                            page.work.run(
                                async move { store.set_key_verified(fingerprint, verified).await },
                                |()| {},
                            );
                        },
                    )
                    .disabled(page.work.busy),
                )
            },
        ))
}

/// A key pair without its certificate: what to do to finish it.
fn request(page: Page) -> impl IntoElement {
    let store = page.scope.store;
    let id = page.id;
    page.unlocking(move |form| {
        form.row(
            ui::setting(tr("security.request.title"))
                .hint(tr("security.request.hint"))
                .control(page.hand_out("certificate-request.csr", move || {
                    let passphrase = entered(page.current);
                    async move {
                        store.unlock_for(id, passphrase).await?;
                        store.certificate_request(id).await
                    }
                })),
        )
        .row(ui::setting(tr("security.request.issued")).control(
            ui::button(Variant::Primary, tr("security.request.import")).on_press(move || {
                page.scope.leave(untracked(|| page.typed()), move || {
                    page.scope.open(super::Sheet::New { import: true });
                });
            }),
        ))
    })
}

/// Accepts a certificate no authority vouches for, address by address.
fn trusted_senders(page: Page) -> impl IntoElement {
    let store = page.scope.store;
    let addresses = move || {
        page.key
            .with(|key| key.as_ref().map(|key| key.addresses.clone()))
            .unwrap_or_default()
    };
    let rows = move || {
        view()
            .children(
                addresses()
                    .into_iter()
                    .map(|address| {
                        let known = address.clone();
                        let trusted = computed(move || {
                            let fingerprint = page.read(|key| key.fingerprint.clone());
                            page.trust
                                .ready(|trust| {
                                    trust.certificates.iter().any(|entry| {
                                        entry.address == known && entry.fingerprint == fingerprint
                                    })
                                })
                                .unwrap_or(false)
                        });
                        let title = address.clone();
                        ui::entry_row(
                            move || title.clone(),
                            move || {
                                nsh_core::t!(if trusted.get() {
                                    "security.accept.on"
                                } else {
                                    "security.accept.off"
                                })
                            },
                            dynamic(move || {
                                let accept = !trusted.get();
                                let name = address.clone();
                                let address = address.clone();
                                row_button(
                                    if accept {
                                        "security.accept.add"
                                    } else {
                                        "security.accept.remove"
                                    },
                                    move || name.clone(),
                                    move || {
                                        let fingerprint =
                                            untracked(|| page.read(|k| k.fingerprint.clone()));
                                        let address = address.clone();
                                        page.work.run(
                                            async move {
                                                store
                                                    .set_smime_trusted(fingerprint, address, accept)
                                                    .await
                                            },
                                            |()| {},
                                        );
                                    },
                                )
                            }),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
            .into_element()
    };
    ui::section(
        tr("security.accept.title"),
        view()
            .gap_2()
            .child(ui::note(tr("security.accept.hint")))
            .child(fed(page.trust, rows)),
    )
}

fn tasks(page: Page) -> impl IntoElement {
    let row = move |shown: fn(&KeyInfo) -> bool, glyph: Icon, label: &'static str, task: Task| {
        when(
            move || page.is(shown),
            move || ui::nav_row(glyph, tr(label)).on_press(move || page.open(task)),
        )
    };
    view()
        .child(row(
            |key| !key.pending,
            Icon::Download,
            "security.export.open",
            Task::Export,
        ))
        .child(row(
            |key| key.secret,
            Icon::Lock,
            "security.passphrase.title",
            Task::Passphrase,
        ))
        .child(row(
            changeable,
            Icon::Refresh,
            "security.expiry.title",
            Task::Expiry,
        ))
        .child(row(
            changeable,
            Icon::Globe,
            "security.publish.open",
            Task::Publish,
        ))
        .child(row(
            changeable,
            Icon::ShieldAlert,
            "security.revoke.open",
            Task::Revoke,
        ))
        .child(row(
            |key| key.revoked && key.scheme == CryptoScheme::OpenPgp,
            Icon::ShieldAlert,
            "security.revoke.certificate",
            Task::Revoke,
        ))
        .child(
            ui::danger_row(Icon::Trash, tr("security.remove.open"))
                .disabled(page.work.busy)
                .on_press(move || page.remove()),
        )
}

/// The engine re-signs only OpenPGP keys of the person's own that still
/// work.
fn changeable(key: &KeyInfo) -> bool {
    key.secret && !key.revoked && key.scheme == CryptoScheme::OpenPgp
}

fn origin_label(origin: KeyOrigin) -> &'static str {
    match origin {
        KeyOrigin::Imported => "security.origin.imported",
        KeyOrigin::Generated => "security.origin.generated",
        KeyOrigin::Autocrypt => "security.origin.autocrypt",
        KeyOrigin::Signature => "security.origin.signature",
        KeyOrigin::Directory => "security.origin.directory",
        KeyOrigin::Wkd => "security.origin.wkd",
        KeyOrigin::Keyserver => "security.origin.keyserver",
    }
}

fn export(page: Page) -> impl IntoElement {
    let store = page.scope.store;
    let id = page.id;
    let smime = untracked(|| page.is(|key| key.scheme == CryptoScheme::Smime));
    let filename = if smime {
        "certificate.pem"
    } else {
        "public-key.asc"
    };
    view()
        .gap_6()
        .child(
            ui::form().row(
                ui::setting(tr("security.export.public"))
                    .hint(tr("security.export.public_hint"))
                    .control(page.hand_out(filename, move || store.export_key(id))),
            ),
        )
        .child(untracked(|| page.is(|key| key.secret)).then(|| {
            // A .p12 is binary: only a file can hold it.
            if smime && !files::can_save() {
                ui::form_section(
                    tr("security.export.secret"),
                    ui::form().row(ui::note(tr("security.export.secret_desktop"))),
                )
            } else {
                backup(page).into_element()
            }
        }))
}

fn backup(page: Page) -> impl IntoElement {
    let store = page.scope.store;
    let id = page.id;
    let save = move || {
        let new = match page.new.value() {
            Ok(new) => new,
            Err(message) => return page.work.refuse(message),
        };
        let current = entered(page.current);
        page.work.run_telling(
            async move {
                store.unlock_for(id, current).await?;
                let export = store.export_secret_key(id, new).await?;
                if files::can_save() {
                    return files::save(export.filename, export.data.0).await;
                }
                match export.format {
                    SecretKeyFormat::OpenPgpArmor => {
                        let text = String::from_utf8(export.data.0)
                            .map_err(|error| Message::Internal(error.to_string()))?;
                        files::copy(text).await?;
                        Ok(true)
                    }
                    SecretKeyFormat::Pkcs12 => {
                        Err(Message::Label("security.export.secret_desktop"))
                    }
                }
            },
            |kept| kept.then_some("security.export.secret_done"),
            move |kept| {
                if kept {
                    page.forget();
                }
            },
        );
    };
    page.unlocking(move |form| {
        ui::form_section(
            tr("security.export.secret"),
            page.new
                .rows(form, "security.export.passphrase")
                .row(
                    view().flex_row().justify_end().child(
                        ui::button(
                            Variant::Primary,
                            tr(if files::can_save() {
                                "security.export.save_secret"
                            } else {
                                "security.export.copy_secret"
                            }),
                        )
                        .disabled(page.work.busy)
                        .busy(page.work.busy)
                        .on_press(save),
                    ),
                )
                .footer(tr("security.export.secret_hint")),
        )
    })
}

fn passphrase(page: Page) -> impl IntoElement {
    let store = page.scope.store;
    let id = page.id;
    view()
        .gap_6()
        .child(when(
            move || page.is(|key| key.protected),
            move || {
                ui::form()
                    .row(
                        ui::text_field("security.passphrase.current", page.current)
                            .masked()
                            .auto_focus()
                            .disabled(page.work.locks())
                            .inline(),
                    )
                    .row(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .justify_end()
                            .gap_2()
                            .child(
                                ui::button(Variant::Outline, tr("security.passphrase.unlock"))
                                    .disabled(page.work.busy)
                                    .on_press(move || match entered(page.current) {
                                        None => page
                                            .work
                                            .refuse(Message::Label("security.passphrase.empty")),
                                        Some(text) => page.work.run_telling(
                                            async move { store.unlock_key(id, text).await },
                                            |()| Some("security.passphrase.unlocked"),
                                            move |()| page.current.set(String::new()),
                                        ),
                                    }),
                            )
                            .child(
                                ui::button(Variant::Outline, tr("security.passphrase.lock"))
                                    .disabled(page.work.busy)
                                    .on_press(move || {
                                        page.work
                                            .run_notice("security.passphrase.locked", async move {
                                                store.lock_key(id).await
                                            });
                                    }),
                            )
                            .child(
                                ui::button(Variant::Danger, tr("security.passphrase.remove"))
                                    .disabled(page.work.busy)
                                    .on_press(move || {
                                        page.scope.confirm(
                                            nsh_core::t!("security.passphrase.remove_confirm"),
                                            "security.passphrase.remove_detail",
                                            "security.passphrase.remove",
                                            move || {
                                                page.change_passphrase(
                                                    None,
                                                    "security.passphrase.removed",
                                                );
                                            },
                                        );
                                    }),
                            ),
                    )
            },
        ))
        .child(
            page.new
                .rows(ui::form(), "security.passphrase.new")
                .footer(tr("security.passphrase.hint")),
        )
}

fn expiration(page: Page) -> impl IntoElement {
    ui::form()
        .row(ui::fact_row(tr("security.expiry.now"), move || {
            page.read(expiry)
        }))
        .row(select(
            "security.expiry.new",
            expiry_options,
            move || Some(page.days.get()),
            move |days| page.days.set(days),
        ))
        .row_when(
            move || page.is(|key| key.protected),
            move || page.unlock_field(),
        )
        .footer(tr("security.expiry.hint"))
}

pub(super) fn expiry_options() -> Vec<(Option<u32>, String)> {
    [
        (None, "security.expiry.never"),
        (Some(365), "security.expiry.one_year"),
        (Some(730), "security.expiry.two_years"),
        (Some(1825), "security.expiry.five_years"),
    ]
    .into_iter()
    .map(|(days, label)| (days, nsh_core::t!(label)))
    .collect()
}

fn publish(page: Page) -> impl IntoElement {
    let store = page.scope.store;
    let id = page.id;
    let target_row = move |title: String, idle: &'static str, target: KeyPublishTarget| {
        let shown = target.clone();
        let name = title.clone();
        ui::entry_row(
            move || title.clone(),
            move || {
                page.scope
                    .publications
                    .ready(|publications| {
                        publications
                            .iter()
                            .find(|entry| entry.key == id && entry.target == shown)
                            .map(|entry| publication_text(&entry.state, entry.updated))
                    })
                    .flatten()
                    .unwrap_or_else(|| nsh_core::t!(idle))
            },
            row_button(
                "security.publish.action",
                move || name.clone(),
                move || {
                    let target = target.clone();
                    page.work.run_notice("security.publish.done", async move {
                        store.publish_key(id, target).await
                    });
                },
            )
            .disabled(page.work.busy),
        )
        .into_element()
    };
    view()
        .gap_6()
        .child(ui::note(tr("security.publish.hint")))
        .child(ui::section(
            tr("security.publish.provider"),
            dynamic(move || {
                let addresses = page
                    .key
                    .with(|key| key.as_ref().map(|key| key.addresses.clone()))
                    .unwrap_or_default();
                view().children(
                    addresses
                        .into_iter()
                        .filter_map(|address| {
                            let parsed = EmailAddress::parse(&address).ok()?;
                            Some(target_row(
                                address,
                                "security.publish.provider_hint",
                                KeyPublishTarget::WebKeyDirectory { address: parsed },
                            ))
                        })
                        .collect::<Vec<_>>(),
                )
            }),
        ))
        .child(ui::section(
            tr("security.keyservers.title"),
            fed(page.scope.keyservers, move || {
                dynamic(move || {
                    let servers = page
                        .scope
                        .keyservers
                        .ready(Clone::clone)
                        .unwrap_or_default();
                    if servers.is_empty() {
                        return ui::note(tr("security.keyservers.empty")).into_element();
                    }
                    view()
                        .children(
                            servers
                                .into_iter()
                                .map(|server| {
                                    target_row(
                                        server.url.clone(),
                                        super::advanced::protocol_label(server.protocol),
                                        KeyPublishTarget::Keyserver { url: server.url },
                                    )
                                })
                                .collect::<Vec<_>>(),
                        )
                        .into_element()
                })
                .into_element()
            }),
        ))
}

fn publication_text(state: &KeyPublicationState, updated: i64) -> String {
    match state {
        KeyPublicationState::Submitted => {
            nsh_core::t!("security.publish.submitted", date = ui::full_date(updated))
        }
        KeyPublicationState::Uploaded { addresses, .. } => {
            let pending = addresses
                .iter()
                .filter(|entry| entry.status == VerificationStatus::Pending)
                .map(|entry| entry.address.as_str())
                .collect::<Vec<_>>();
            if !pending.is_empty() {
                nsh_core::t!("security.publish.pending", addresses = pending.join(", "))
            } else if addresses
                .iter()
                .any(|entry| entry.status == VerificationStatus::Published)
            {
                nsh_core::t!("security.publish.published")
            } else if addresses
                .iter()
                .any(|entry| entry.status == VerificationStatus::Revoked)
            {
                nsh_core::t!("security.publish.revoked")
            } else {
                nsh_core::t!("security.publish.unlisted")
            }
        }
        KeyPublicationState::AwaitingConfirmation { .. } => {
            nsh_core::t!("security.publish.awaiting")
        }
        KeyPublicationState::Confirmed => nsh_core::t!("security.publish.confirmed"),
    }
}

fn revoke(page: Page) -> impl IntoElement {
    let store = page.scope.store;
    let id = page.id;
    when(
        move || page.is(|key| key.revoked),
        move || {
            ui::form().row(
                ui::setting(tr("security.revoke.certificate"))
                    .hint(tr("security.revoke.certificate_hint"))
                    .control(
                        page.hand_out("revocation.asc", move || store.revocation_certificate(id)),
                    ),
            )
        },
    )
    .otherwise(move || {
        ui::form()
            .row(select(
                "security.revoke.reason",
                || {
                    [
                        (
                            KeyRevocationReason::Unspecified,
                            "security.revoke.unspecified",
                        ),
                        (
                            KeyRevocationReason::Superseded,
                            "security.revoke.superseded",
                        ),
                        (
                            KeyRevocationReason::Compromised,
                            "security.revoke.compromised",
                        ),
                        (KeyRevocationReason::Retired, "security.revoke.retired"),
                    ]
                    .into_iter()
                    .map(|(reason, label)| (reason, nsh_core::t!(label)))
                    .collect()
                },
                move || Some(page.reason.get()),
                move |reason| page.reason.set(reason),
            ))
            .row(
                ui::text_field("security.revoke.description", page.description)
                    .placeholder("common.optional")
                    .disabled(page.work.locks())
                    .inline(),
            )
            .row_when(
                move || page.is(|key| key.protected),
                move || page.unlock_field(),
            )
            .footer(tr("security.revoke.hint"))
    })
}
