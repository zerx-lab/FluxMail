//! The forms behind the expert settings' Add buttons.

use fluxmail_proto::{
    CertificateInfo, CryptoScheme, DirectoryLogin, DirectorySearch, KeyId, Keyserver,
    KeyserverProtocol, NewDirectory, Security,
};
use nsh_core::prelude::*;

use super::{Scope, Work, commit, entered, files, owner_name, quiet, select};
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, Icon, Variant},
};

/// Whether any of the fields holds something (tracked).
fn typed(fields: &[Signal<String>]) -> bool {
    fields
        .iter()
        .any(|field| field.with(|text| !text.is_empty()))
}

/// Authorities to judge, and the text they were read from: exactly what is
/// added once they are trusted.
#[derive(Clone, PartialEq)]
struct Offered {
    pem: String,
    certificates: Vec<CertificateInfo>,
}

/// Adds authorities in two steps: where they come from, then each of them
/// with its fingerprint, trusted only once that was compared.
pub(super) fn authority(scope: Scope) -> impl IntoElement {
    let store = scope.store;
    let work = Work::new(store);
    let pasted = signal(String::new());
    let offered = signal(None::<Offered>);
    let compared = signal(false);
    scope.hold(move || offered.with(Option::is_some) || typed(&[pasted]));
    let read = move |pem: String| match store.read_smime_authorities(&pem) {
        Ok(certificates) => batch(|| {
            work.turn();
            compared.set(false);
            offered.set(Some(Offered { pem, certificates }));
        }),
        Err(message) => work.refuse(message),
    };
    let dismiss = move || {
        if offered.with_untracked(Option::is_some) {
            batch(|| {
                work.turn();
                offered.set(None);
            });
        } else {
            scope.leave(untracked(|| typed(&[pasted])), move || scope.close());
        }
    };
    let trust = move || {
        let Some(pem) =
            offered.with_untracked(|offered| offered.as_ref().map(|offered| offered.pem.clone()))
        else {
            return;
        };
        work.run_telling(
            async move { store.add_smime_authority(pem).await },
            |()| Some("security.authorities.added"),
            move |()| scope.close(),
        );
    };
    super::sheet(
        scope,
        work,
        ui::DIALOG_WIDTH,
        tr("security.authorities.add_title"),
        dismiss,
        move || {
            if let Some(certificates) =
                offered.with(|offered| offered.as_ref().map(|offered| offered.certificates.clone()))
            {
                return untracked(|| {
                    ui::slide(judged(work, &certificates, compared), ui::SLIDE_LG).into_element()
                });
            }
            view()
                .gap_4()
                .child(
                    ui::icon_label_button(
                        Variant::Outline,
                        Icon::File,
                        tr("security.import.choose"),
                    )
                    .self_start()
                    .disabled(work.busy)
                    .on_press(move || {
                        work.run(files::pick(), move |picked| {
                            let Some(picked) = picked else { return };
                            match String::from_utf8(picked.data) {
                                Ok(pem) => read(pem),
                                Err(_) => {
                                    work.refuse(Message::Label("security.authorities.not_pem"));
                                }
                            }
                        });
                    }),
                )
                .child(
                    ui::text_field("security.authorities.paste", pasted)
                        .code()
                        .multiline(),
                )
                .into_element()
        },
        move || {
            if offered.with(Option::is_some) {
                return vec![
                    quiet("nav.back", dismiss),
                    ui::button(Variant::Danger, tr("security.authorities.add_action"))
                        .disabled(move || work.busy.get() || !compared.get())
                        .busy(work.busy)
                        .on_press(trust)
                        .into_element(),
                ];
            }
            vec![
                quiet("common.cancel", dismiss),
                commit(work, "security.authorities.review", move || {
                    match entered(pasted) {
                        Some(pem) => read(pem),
                        None => work.refuse(Message::Label("security.import.empty")),
                    }
                }),
            ]
        },
    )
}

/// Every certificate that would be trusted, and the person's word that they
/// compared the fingerprints.
fn judged(
    work: Work,
    certificates: &[CertificateInfo],
    compared: Signal<bool>,
) -> impl IntoElement + use<> {
    let count = certificates.len();
    view()
        .gap_4()
        .child(
            (count > 1).then(|| {
                ui::note(move || nsh_core::t!("security.authorities.several", count = count))
            }),
        )
        .children(
            certificates
                .iter()
                .map(|certificate| ui::form().row(ui::certificate_facts(certificate)))
                .collect::<Vec<_>>(),
        )
        .child(ui::caution(tr("security.authorities.risk")))
        .child(
            ui::form().row(
                ui::switch_row(
                    "network.check.compared",
                    Some("network.authority.compared_hint"),
                    move || compared.get(),
                    move |on| compared.set(on),
                )
                .disabled(work.busy),
            ),
        )
}

pub(super) fn keyserver(scope: Scope) -> impl IntoElement {
    let store = scope.store;
    let work = Work::new(store);
    let url = signal(String::new());
    let protocol = signal(KeyserverProtocol::Vks);
    scope.hold(move || typed(&[url]));
    let dismiss = move || scope.leave(untracked(|| typed(&[url])), move || scope.close());
    let add = move || {
        let text = url.get_untracked().trim().to_owned();
        if text.is_empty() {
            return work.refuse(Message::Label("security.keyservers.url_empty"));
        }
        let server = Keyserver {
            url: if text.contains("://") {
                text
            } else {
                format!("https://{text}")
            },
            protocol: protocol.get_untracked(),
        };
        work.run(
            async move { store.add_keyserver(server).await },
            move |()| scope.close(),
        );
    };
    super::sheet(
        scope,
        work,
        ui::FORM_DIALOG_WIDTH,
        tr("security.keyservers.add_title"),
        dismiss,
        move || {
            ui::form()
                .row(
                    ui::text_field("security.keyservers.url", url)
                        .code()
                        .placeholder("security.keyservers.url_example")
                        .auto_focus()
                        .disabled(work.locks())
                        .on_submit(add)
                        .inline(),
                )
                .row(select(
                    "security.keyservers.protocol",
                    || {
                        [KeyserverProtocol::Vks, KeyserverProtocol::Hkp]
                            .into_iter()
                            .map(|protocol| {
                                (
                                    protocol,
                                    nsh_core::t!(super::advanced::protocol_label(protocol)),
                                )
                            })
                            .collect()
                    },
                    move || Some(protocol.get()),
                    move |next| protocol.set(next),
                ))
                .into_element()
        },
        move || {
            vec![
                quiet("common.cancel", dismiss),
                commit(work, "security.keyservers.add_action", add),
            ]
        },
    )
}

/// How a directory knows who is asking.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SignIn {
    Anonymous,
    Password,
    Certificate,
}

#[derive(Clone, Copy)]
struct DirectoryForm {
    scope: Scope,
    work: Work,
    name: Signal<String>,
    host: Signal<String>,
    port: Signal<String>,
    security: Signal<Security>,
    base: Signal<String>,
    sign_in: Signal<SignIn>,
    dn: Signal<String>,
    password: Signal<String>,
    certificate: Signal<Option<KeyId>>,
    more: Signal<bool>,
    limit: Signal<String>,
    filter: Signal<String>,
    attributes: Signal<String>,
}

fn usual_port(security: Security) -> u16 {
    match security {
        Security::Tls => 636,
        Security::StartTls | Security::Plain => 389,
    }
}

pub(super) fn directory(scope: Scope) -> impl IntoElement {
    let text = || signal(String::new());
    let form = DirectoryForm {
        scope,
        work: Work::new(scope.store),
        name: text(),
        host: text(),
        port: text(),
        security: signal(Security::Tls),
        base: text(),
        sign_in: signal(SignIn::Anonymous),
        dn: text(),
        password: text(),
        certificate: signal(None),
        more: signal(false),
        limit: text(),
        filter: text(),
        attributes: text(),
    };
    form.work.secrets.guard(move || {
        form.password.try_set(String::new());
    });
    scope.hold(move || form.typed());
    super::sheet(
        scope,
        form.work,
        ui::FORM_DIALOG_WIDTH,
        tr("security.directories.add_title"),
        move || form.dismiss(),
        move || form.fields().into_element(),
        move || {
            vec![
                quiet("common.cancel", move || form.dismiss()),
                commit(form.work, "security.directories.add_action", move || {
                    form.add();
                }),
            ]
        },
    )
}

impl DirectoryForm {
    /// Whether anything was typed (tracked).
    fn typed(self) -> bool {
        typed(&[
            self.name,
            self.host,
            self.port,
            self.base,
            self.dn,
            self.password,
            self.limit,
            self.filter,
            self.attributes,
        ])
    }

    fn dismiss(self) {
        let dirty = untracked(|| self.typed());
        self.scope.leave(dirty, move || self.scope.close());
    }

    /// The certificates of the person's own that can sign in.
    fn certificates(self) -> Vec<(KeyId, String)> {
        self.scope
            .keys
            .ready(|keys| {
                keys.iter()
                    .filter(|key| key.secret && !key.pending && key.scheme == CryptoScheme::Smime)
                    .map(|key| (key.id, owner_name(key)))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn certificate(self) -> Option<KeyId> {
        self.certificate
            .get()
            .or_else(|| self.certificates().first().map(|(id, _)| *id))
    }

    fn read(self) -> Result<NewDirectory, Message> {
        let trimmed = |field: Signal<String>| field.with_untracked(|text| text.trim().to_owned());
        let host = trimmed(self.host);
        let base_dn = trimmed(self.base);
        if host.is_empty() || base_dn.is_empty() {
            return Err(Message::Label("security.directories.incomplete"));
        }
        let security = self.security.get_untracked();
        let port = trimmed(self.port);
        let port = if port.is_empty() {
            usual_port(security)
        } else {
            port.parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or(Message::Label("security.directories.port_invalid"))?
        };
        let name = trimmed(self.name);
        let limit = trimmed(self.limit);
        let result_limit = if limit.is_empty() {
            None
        } else {
            Some(
                limit
                    .parse::<u32>()
                    .map_err(|_| Message::Label("security.directories.limit_invalid"))?,
            )
        };
        let filter = trimmed(self.filter);
        let sign_in = self.sign_in.get_untracked();
        Ok(NewDirectory {
            name: if name.is_empty() { host.clone() } else { name },
            host,
            port,
            security,
            base_dn,
            login: (sign_in == SignIn::Password).then(|| DirectoryLogin {
                dn: trimmed(self.dn),
                password: self.password.get_untracked(),
            }),
            client_certificate: if sign_in == SignIn::Certificate {
                Some(
                    untracked(|| self.certificate())
                        .ok_or(Message::Label("security.directories.no_certificate"))?,
                )
            } else {
                None
            },
            search: DirectorySearch {
                result_limit,
                filter: (!filter.is_empty()).then_some(filter),
                attributes: self.attributes.with_untracked(|text| {
                    text.split([',', ' '])
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .collect()
                }),
            },
        })
    }

    fn add(self) {
        let store = self.scope.store;
        match self.read() {
            Err(message) => self.work.refuse(message),
            Ok(directory) => self.work.run(
                async move { store.add_directory(directory).await },
                move |()| self.scope.close(),
            ),
        }
    }

    fn fields(self) -> impl IntoElement {
        view()
            .gap_6()
            .child(ui::form_section(
                tr("security.directories.group_directory"),
                self.directory_rows(),
            ))
            .child(ui::form_section(
                tr("security.directories.group_sign_in"),
                self.sign_in_rows(),
            ))
            .child(
                view()
                    .gap_2()
                    .child(
                        ui::disclosure_button(
                            tr("security.directories.search"),
                            tr("security.directories.search_hint"),
                            move || self.more.get(),
                        )
                        .on_press(move || self.more.update(|open| *open = !*open)),
                    )
                    .child(when(self.more, move || ui::cross_fade(self.search_rows()))),
            )
    }

    fn directory_rows(self) -> ui::Form {
        let busy = self.work.locks();
        ui::form()
            .row(
                ui::text_field("security.directories.name", self.name)
                    .placeholder("common.optional")
                    .auto_focus()
                    .disabled(busy)
                    .inline(),
            )
            .row(
                ui::text_field("security.directories.host", self.host)
                    .code()
                    .placeholder("security.directories.host_example")
                    .disabled(busy)
                    .inline(),
            )
            .row(
                ui::text_field("security.directories.port", self.port)
                    .placeholder_value(move || usual_port(self.security.get()).to_string())
                    .disabled(busy)
                    .inline(),
            )
            .row(select(
                "security.directories.security",
                || {
                    [
                        (Security::Tls, "security.directories.tls"),
                        (Security::StartTls, "security.directories.starttls"),
                        (Security::Plain, "security.directories.plain"),
                    ]
                    .into_iter()
                    .map(|(security, label)| (security, nsh_core::t!(label)))
                    .collect()
                },
                move || Some(self.security.get()),
                move |security| self.security.set(security),
            ))
            .row(
                ui::text_field("security.directories.base", self.base)
                    .code()
                    .placeholder("security.directories.base_example")
                    .disabled(busy)
                    .inline(),
            )
    }

    fn sign_in_rows(self) -> ui::Form {
        let busy = self.work.locks();
        let password = move || self.sign_in.get() == SignIn::Password;
        ui::form()
            .row(select(
                "security.directories.sign_in",
                || {
                    [
                        (SignIn::Anonymous, "security.directories.anonymous"),
                        (SignIn::Password, "security.directories.password_login"),
                        (SignIn::Certificate, "security.directories.certificate"),
                    ]
                    .into_iter()
                    .map(|(sign_in, label)| (sign_in, nsh_core::t!(label)))
                    .collect()
                },
                move || Some(self.sign_in.get()),
                move |sign_in| {
                    self.work.secrets.wipe();
                    self.sign_in.set(sign_in);
                },
            ))
            .row_when(password, move || {
                ui::text_field("security.directories.dn", self.dn)
                    .code()
                    .disabled(busy)
                    .inline()
            })
            .row_when(password, move || {
                ui::text_field("security.directories.password", self.password)
                    .masked()
                    .disabled(busy)
                    .inline()
            })
            .row_when(
                move || self.sign_in.get() == SignIn::Certificate,
                move || {
                    when(
                        move || !self.certificates().is_empty(),
                        move || {
                            select(
                                "security.directories.certificate",
                                move || self.certificates(),
                                move || self.certificate(),
                                move |id| self.certificate.set(Some(id)),
                            )
                        },
                    )
                    .otherwise(|| ui::note(tr("security.directories.no_certificate")))
                },
            )
    }

    fn search_rows(self) -> ui::Form {
        let busy = self.work.locks();
        ui::form()
            .row(
                ui::text_field("security.directories.limit", self.limit)
                    .placeholder("common.optional")
                    .disabled(busy)
                    .inline(),
            )
            .row(
                ui::text_field("security.directories.filter", self.filter)
                    .code()
                    .placeholder("security.directories.filter_example")
                    .disabled(busy)
                    .inline(),
            )
            .row(
                ui::text_field("security.directories.attributes", self.attributes)
                    .code()
                    .placeholder("common.optional")
                    .disabled(busy)
                    .inline(),
            )
    }
}
