//! Looking at the certificate a server presents and deciding whether to
//! trust it. Opened from the settings, and from wherever a connection was
//! refused, over whatever is open there.

use fluxmail_proto::{AccountId, CertificateInfo, Endpoint, PinKind, Security, ServerProtocol};
use nsh_core::prelude::*;

use super::{Task, dialog_actions};
use crate::{
    i18n::tr,
    store::{CertificateCheck, Message, Server, Store, use_store},
    ui::{self, Icon, ModalPlacement, OptionMark, Variant},
};

const PROTOCOLS: [(ServerProtocol, &str); 5] = [
    (ServerProtocol::Imap, "network.check.imap"),
    (ServerProtocol::Pop3, "network.check.pop3"),
    (ServerProtocol::Smtp, "network.check.smtp"),
    (ServerProtocol::ManageSieve, "network.check.sieve"),
    (ServerProtocol::Https, "network.check.https"),
];

fn protocol_key(protocol: ServerProtocol) -> &'static str {
    PROTOCOLS
        .iter()
        .find(|(known, _)| *known == protocol)
        .map_or("network.check.https", |(_, key)| key)
}

/// The usual encrypted port of a kind of server, and how TLS starts there.
fn usual(protocol: ServerProtocol) -> (u16, Security) {
    match protocol {
        ServerProtocol::Imap => (993, Security::Tls),
        ServerProtocol::Pop3 => (995, Security::Tls),
        ServerProtocol::Smtp => (465, Security::Tls),
        ServerProtocol::ManageSieve => (4190, Security::StartTls),
        ServerProtocol::Https => (443, Security::Tls),
    }
}

/// How to reach `host:port`: as an account does, else by its port.
pub(super) fn server_at(store: Store, host: &str, port: u16) -> Server {
    let known = untracked(|| store.known_servers())
        .into_iter()
        .find(|server| {
            server.endpoint.port == port && server.endpoint.host.eq_ignore_ascii_case(host)
        });
    known.unwrap_or_else(|| {
        let (protocol, security) = match port {
            993 => (ServerProtocol::Imap, Security::Tls),
            143 => (ServerProtocol::Imap, Security::StartTls),
            995 => (ServerProtocol::Pop3, Security::Tls),
            110 => (ServerProtocol::Pop3, Security::StartTls),
            465 => (ServerProtocol::Smtp, Security::Tls),
            25 | 587 => (ServerProtocol::Smtp, Security::StartTls),
            4190 => (ServerProtocol::ManageSieve, Security::StartTls),
            _ => (ServerProtocol::Https, Security::Tls),
        };
        Server {
            protocol,
            endpoint: Endpoint {
                host: host.to_owned(),
                port,
                security,
            },
        }
    })
}

#[derive(Clone, PartialEq)]
enum Step {
    /// Which server to look at, with why it is asked where a search for a
    /// refused certificate ended here.
    Choose(Option<&'static str>),
    Fetching,
    Failed(Vec<Server>, Message),
    Judge {
        server: Server,
        certificate: CertificateInfo,
        /// The server presents another certificate than the refused one.
        replaced: bool,
    },
}

/// Finds the certificate to judge among those `servers` present. With
/// several servers and a refused certificate only that one is offered by
/// itself: another server's must not be trusted in its place. Each is reached
/// by the route of `account`. Where none is named, a refused one was met on the
/// app's own route, as by an account being added; any other is reached as the
/// account that uses it does.
async fn look(
    store: Store,
    servers: Vec<Server>,
    refused: Option<String>,
    account: Option<AccountId>,
) -> Step {
    let mut seen = None;
    let mut failure = None;
    for server in &servers {
        let route = account.or_else(|| {
            refused
                .is_none()
                .then(|| store.account_using(server))
                .flatten()
        });
        match store.server_certificates(server.clone(), route).await {
            Ok(chain) => {
                let Some(certificate) = chain.into_iter().next() else {
                    continue;
                };
                let wanted = refused
                    .as_ref()
                    .is_none_or(|refused| refused.eq_ignore_ascii_case(&certificate.sha256));
                if wanted {
                    return Step::Judge {
                        server: server.clone(),
                        certificate,
                        replaced: false,
                    };
                }
                seen = Some((server.clone(), certificate));
            }
            Err(message) => failure = Some(message),
        }
    }
    match (seen, failure) {
        (Some((server, certificate)), _) if servers.len() == 1 => Step::Judge {
            server,
            certificate,
            replaced: true,
        },
        (Some(_), _) => Step::Choose(Some("network.check.not_found")),
        (None, failure) => Step::Failed(
            servers,
            failure.unwrap_or(Message::Label("network.check.no_certificate")),
        ),
    }
}

/// The certificate check, over the whole window while one is asked for.
pub(crate) fn certificate_review() -> impl IntoElement {
    let store = use_store();
    dynamic(move || {
        store
            .certificate_check()
            .map(|check| untracked(|| review(store, check).into_element()))
    })
}

fn review(store: Store, check: CertificateCheck) -> impl IntoElement {
    let CertificateCheck {
        servers,
        refused,
        account,
    } = check;
    let task = Task::new(store);
    let step = signal(Step::Choose(None));
    let fetch = move |servers: Vec<Server>| {
        step.set(Step::Fetching);
        let refused = refused.clone();
        task.run(
            async move { Ok(look(store, servers, refused, account).await) },
            move |found| step.set(found),
        );
    };
    // The pins in force say whether this certificate is trusted already.
    store.run_operation(async move {
        if let Err(error) = store.load_network().await {
            log::warn!("the certificate pins are unknown: {}", error.text());
        }
    });
    if !servers.is_empty() {
        fetch(servers);
    }
    // Trusting cannot be called back half way; a lookup can be left.
    let close = move || {
        if !(task.busy.get_untracked()
            && step.with_untracked(|step| matches!(step, Step::Judge { .. })))
        {
            store.close_certificate_check();
        }
    };
    ui::modal(
        tr("network.check.title"),
        ui::FORM_DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        close,
        view()
            .style_when(ui::is_compact, |style| style.flex_1())
            .child(ui::dialog_title_when(
                tr("network.check.title"),
                move || step.with(|step| matches!(step, Step::Choose(_) | Step::Judge { .. })),
                close,
            ))
            .child(dynamic(move || {
                let shown = step.get();
                let fetch = fetch.clone();
                untracked(|| match shown {
                    Step::Choose(reason) => choose(store, reason, fetch).into_element(),
                    Step::Fetching => ui::dialog_body()
                        .child(ui::loading_state("network.check.fetching"))
                        .into_element(),
                    Step::Failed(servers, message) => ui::dialog_body()
                        .child(ui::error_state(
                            "network.check.failed",
                            message.text(),
                            "common.retry",
                            move || fetch(servers.clone()),
                        ))
                        .into_element(),
                    Step::Judge {
                        server,
                        certificate,
                        replaced,
                    } => ui::cross_fade(judge(
                        task,
                        server,
                        &certificate,
                        replaced,
                        close,
                        move || {
                            store.close_certificate_check();
                            // One not set up yet has nothing to sync.
                            if let Some(account) = account.filter(|id| store.is_set_up(*id)) {
                                store.retry_sync(account);
                            }
                        },
                    ))
                    .into_element(),
                })
            })),
    )
}

fn choose(
    store: Store,
    reason: Option<&'static str>,
    fetch: impl Fn(Vec<Server>) + Clone + 'static,
) -> impl IntoElement {
    let known = store.known_servers();
    let protocol = signal(ServerProtocol::Imap);
    let host = signal(String::new());
    let port = signal(usual(ServerProtocol::Imap).0.to_string());
    let upgrades = signal(false);
    let error = signal(None::<&'static str>);
    let pick = fetch.clone();
    let submit = move || {
        let name = host.with_untracked(|host| host.trim().to_owned());
        if name.is_empty() {
            return error.set(Some("network.check.host_missing"));
        }
        let Some(port) = port
            .with_untracked(|port| port.trim().parse::<u16>())
            .ok()
            .filter(|port| *port > 0)
        else {
            return error.set(Some("network.proxy.port_invalid"));
        };
        fetch(vec![Server {
            protocol: protocol.get_untracked(),
            endpoint: Endpoint {
                host: name,
                port,
                security: if upgrades.get_untracked() {
                    Security::StartTls
                } else {
                    Security::Tls
                },
            },
        }]);
    };
    let trigger = ui::dropdown_field_trigger(
        move || SharedString::from(nsh_core::t!(protocol_key(protocol.get()))),
        tr("network.check.kind"),
        || true,
    );
    view()
        .flex_shrink(1.0)
        .child(
            scroll().flex_shrink(1.0).max_h(px(520.0)).child(
                ui::dialog_body()
                    .gap_6()
                    .child(reason.map(|reason| ui::note(tr(reason))))
                    .child((!known.is_empty()).then(|| {
                        view()
                            .gap_1()
                            .child(ui::caption(tr("network.check.known")))
                            .children(
                                known
                                    .into_iter()
                                    .map(|server| {
                                        let name = format!(
                                            "{}:{}",
                                            server.endpoint.host, server.endpoint.port
                                        );
                                        let key = protocol_key(server.protocol);
                                        let shown = stored(name);
                                        let pick = pick.clone();
                                        ui::option_button(
                                            OptionMark::Glyph(Icon::Globe),
                                            move || shown.with(|name| name.clone()),
                                            tr(key),
                                        )
                                        .on_press(move || pick(vec![server.clone()]))
                                    })
                                    .collect::<Vec<_>>(),
                            )
                    }))
                    .child(
                        view()
                            .gap_2()
                            .child(ui::form_section(
                                tr("network.check.other"),
                                ui::form()
                                    .row(
                                        ui::setting(tr("network.check.kind")).field(
                                            ui::menu(trigger, false).children(
                                                PROTOCOLS
                                                    .into_iter()
                                                    .map(|(option, key)| {
                                                        ui::check_menu_item(
                                                            tr(key),
                                                            move || protocol.get() == option,
                                                            move || {
                                                                let (usual_port, security) =
                                                                    usual(option);
                                                                batch(|| {
                                                                    protocol.set(option);
                                                                    port.set(
                                                                        usual_port.to_string(),
                                                                    );
                                                                    upgrades.set(
                                                                        security
                                                                            == Security::StartTls,
                                                                    );
                                                                });
                                                            },
                                                        )
                                                    })
                                                    .collect::<Vec<_>>(),
                                            ),
                                        ),
                                    )
                                    .row(ui::field_row(
                                        ui::text_field("network.check.host", host)
                                            .code()
                                            .on_edit(move || error.set(None))
                                            .on_submit(submit.clone()),
                                        ui::text_field("network.check.port", port)
                                            .on_edit(move || error.set(None))
                                            .on_submit(submit.clone()),
                                    ))
                                    .row_when(
                                        move || protocol.get() != ServerProtocol::Https,
                                        move || {
                                            ui::switch_row(
                                                "network.check.starttls",
                                                Some("network.check.starttls_hint"),
                                                move || upgrades.get(),
                                                move |on| upgrades.set(on),
                                            )
                                        },
                                    ),
                            ))
                            .child(dynamic(move || {
                                error
                                    .get()
                                    .map(|key| ui::inline_error(tr(key)).into_element())
                            })),
                    ),
            ),
        )
        .child(dialog_actions(
            move || store.close_certificate_check(),
            || false,
            ui::button(Variant::Primary, tr("network.check.fetch")).on_press(submit),
        ))
}

/// How the certificate stands against what is trusted for its server.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Standing {
    certificate: bool,
    key: bool,
    /// Only other certificates and keys are trusted for this server.
    changed: bool,
}

impl Standing {
    fn of(store: Store, server: &Server, sha256: &str, key: Option<&str>) -> Self {
        let mut standing = Self::default();
        let mut others = false;
        for pin in store
            .network()
            .map(|settings| settings.pins)
            .unwrap_or_default()
        {
            if pin.port != server.endpoint.port
                || !pin.host.eq_ignore_ascii_case(&server.endpoint.host)
            {
                continue;
            }
            match pin.kind {
                PinKind::Certificate if pin.sha256.eq_ignore_ascii_case(sha256) => {
                    standing.certificate = true;
                }
                PinKind::PublicKey
                    if key.is_some_and(|key| pin.sha256.eq_ignore_ascii_case(key)) =>
                {
                    standing.key = true;
                }
                PinKind::Certificate | PinKind::PublicKey => others = true,
            }
        }
        standing.changed = others && !standing.trusted();
        standing
    }

    fn trusted(self) -> bool {
        self.certificate || self.key
    }

    fn covers(self, kind: PinKind) -> bool {
        match kind {
            PinKind::Certificate => self.certificate,
            PinKind::PublicKey => self.key,
        }
    }
}

fn judge(
    task: Task,
    server: Server,
    certificate: &CertificateInfo,
    replaced: bool,
    close: impl Fn() + Copy + 'static,
    trusted: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let store = task.store;
    let compared = signal(false);
    let Endpoint { host, port, .. } = server.endpoint.clone();
    let sha256 = certificate.sha256.clone();
    let key = certificate.public_key_sha256.clone();
    let kind = signal(PinKind::Certificate);
    let stands = {
        let (sha256, key) = (sha256.clone(), key.clone());
        computed(move || Standing::of(store, &server, &sha256, key.as_deref()))
    };
    let scope = key.clone().map(|key| scope(task, kind, key));
    let address = format!("{host}:{port}");
    let trust = move || {
        let kind = kind.get_untracked();
        let digest = match kind {
            PinKind::Certificate => Some(sha256.clone()),
            PinKind::PublicKey => key.clone(),
        };
        if let Some(digest) = digest {
            task.run(
                store.trust_server(host.clone(), port, kind, digest),
                move |()| trusted(),
            );
        }
    };
    view()
        .flex_shrink(1.0)
        .child(
            scroll().flex_shrink(1.0).max_h(px(520.0)).child(
                ui::dialog_body()
                    .gap_4()
                    .child(ui::note(move || {
                        SharedString::from(nsh_core::t!(
                            "network.check.presented",
                            server = address.as_str()
                        ))
                    }))
                    .child(replaced.then(|| ui::caution(tr("network.check.replaced"))))
                    .child(ui::form().row(ui::certificate_facts(certificate)))
                    .child(
                        when(
                            move || stands.get().trusted(),
                            move || {
                                ui::note(move || {
                                    SharedString::from(nsh_core::t!(if stands.get().key {
                                        "network.check.trusted_key"
                                    } else {
                                        "network.check.trusted"
                                    }))
                                })
                            },
                        )
                        .otherwise(move || {
                            view()
                                .gap_4()
                                .child(when(
                                    move || stands.get().changed,
                                    || ui::caution(tr("network.check.changed")),
                                ))
                                .child(ui::caution(tr("network.check.risk")))
                                .child(
                                    ui::form().row(
                                        ui::switch_row(
                                            "network.check.compared",
                                            None,
                                            move || compared.get(),
                                            move |on| compared.set(on),
                                        )
                                        .disabled(move || task.busy()),
                                    ),
                                )
                        }),
                    )
                    .child(scope)
                    .child(task.error_line()),
            ),
        )
        .child(dialog_actions(
            close,
            move || task.busy(),
            ui::button(Variant::Danger, move || {
                nsh_core::t!(match kind.get() {
                    PinKind::Certificate => "network.check.trust",
                    PinKind::PublicKey => "network.check.trust_key",
                })
            })
            .busy(move || task.busy())
            // What is trusted already vouches for the other kind: the
            // certificate holds the key.
            .disabled(move || {
                let stands = stands.get();
                task.busy() || stands.covers(kind.get()) || !(stands.trusted() || compared.get())
            })
            .on_press(trust),
        ))
}

/// What exactly to trust, and what happens when the server changes it.
fn scope(task: Task, kind: Signal<PinKind>, key: String) -> impl IntoElement {
    ui::form()
        .row(
            ui::choice(
                "network.check.scope",
                vec![
                    ui::option(PinKind::Certificate, "network.check.scope.certificate"),
                    ui::option(PinKind::PublicKey, "network.check.scope.key"),
                ],
                move || kind.get(),
                move |next| kind.set(next),
            )
            .disabled(move || task.busy())
            .stacked()
            .row(),
        )
        .row_when(
            move || kind.get() == PinKind::PublicKey,
            move || {
                ui::cross_fade(
                    view()
                        .gap_0p5()
                        .child(ui::caption(tr("network.certificate.key_fingerprint")))
                        .child(ui::fingerprint(&key)),
                )
            },
        )
        .footer(move || {
            nsh_core::t!(match kind.get() {
                PinKind::Certificate => "network.check.scope.certificate_hint",
                PinKind::PublicKey => "network.check.scope.key_hint",
            })
        })
}
