//! What the person trusts beyond the usual: single servers' certificates
//! and whole authorities. Nothing is added before it was looked at.

use fluxmail_proto::{CertificateInfo, CertificatePin, PinKind};
use nsh_base::ButtonElement;
use nsh_core::prelude::*;

#[cfg(not(target_arch = "wasm32"))]
use {crate::picked_file::PickedFile, nsh_core::file_dialog::FileFilter, std::io::Read};

use super::{Task, dialog_actions, review};
use crate::{
    i18n::tr,
    store::{CertificateCheck, Message, Store},
    ui::{self, ButtonSize, Icon, ModalPlacement, Variant},
};

/// Far more than any bundle of authorities needs.
#[cfg(not(target_arch = "wasm32"))]
const FILE_LIMIT: u64 = 1024 * 1024;

/// A server with the certificates trusted for it.
#[derive(Clone, PartialEq)]
struct PinnedServer {
    host: String,
    port: u16,
    pins: Vec<CertificatePin>,
}

impl PinnedServer {
    fn name(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

fn servers(pins: Vec<CertificatePin>) -> Vec<PinnedServer> {
    let mut servers: Vec<PinnedServer> = Vec::new();
    for pin in pins {
        match servers
            .iter_mut()
            .find(|server| server.host == pin.host && server.port == pin.port)
        {
            Some(server) => server.pins.push(pin),
            None => servers.push(PinnedServer {
                host: pin.host.clone(),
                port: pin.port,
                pins: vec![pin],
            }),
        }
    }
    servers
}

/// Authorities read from a file, waiting for the person's judgment.
#[derive(Clone, PartialEq)]
struct Offered {
    pem: String,
    certificates: Vec<CertificateInfo>,
}

pub(super) fn section(store: Store) -> impl IntoElement {
    let task = Task::new(store);
    let pinned = computed(move || {
        servers(
            store
                .network()
                .map(|settings| settings.pins)
                .unwrap_or_default(),
        )
    });
    let authorities = computed(move || {
        store
            .network()
            .map(|settings| settings.authorities)
            .unwrap_or_default()
    });
    let offered = signal(None::<Offered>);
    let trusted = view()
        .child(when(
            move || pinned.with(Vec::is_empty) && authorities.with(Vec::is_empty),
            || ui::note(tr("network.certificates.empty")),
        ))
        .child(each(
            move || pinned.get(),
            PinnedServer::name,
            move |server, index| server_row(server, move || index.get() == 0, task),
        ))
        .child(each(
            move || authorities.get(),
            |authority: &CertificateInfo| authority.sha256.clone(),
            move |authority, index| {
                authority_row(
                    authority,
                    move || index.get() == 0 && pinned.with(Vec::is_empty),
                    task,
                )
            },
        ));
    let commands = view().gap_2().child(task.error_line()).child(
        view()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .child(
                ui::icon_label_button(
                    Variant::Outline,
                    Icon::ShieldCheck,
                    tr("network.certificates.check_server"),
                )
                .on_press(move || {
                    store.check_certificate(CertificateCheck::default());
                }),
            )
            .child(
                ui::icon_label_button(Variant::Ghost, Icon::Plus, tr("network.authority.add"))
                    .disabled(move || task.busy())
                    .on_press(move || {
                        task.run(pick_authorities(store), move |picked| {
                            offered.set(picked);
                        });
                    }),
            ),
    );
    view()
        .child(ui::form_section(
            tr("network.certificates.title"),
            ui::form()
                .row(trusted)
                .row(commands)
                .footer(tr("network.certificates.hint")),
        ))
        .child(dynamic(move || {
            offered
                .get()
                .map(|file| untracked(|| authority_dialog(store, file, offered).into_element()))
        }))
}

/// One trusted server or authority in the card: what it is, its commands at
/// the end, and what is trusted under them. A hairline sets off all but the
/// `first`.
fn entry(
    first: impl Fn() -> bool + 'static,
    glyph: Icon,
    title: impl Fn() -> String + 'static,
    kind: &'static str,
    details: impl IntoElement,
    actions: impl IntoElement,
) -> impl IntoElement {
    view()
        .gap_2()
        .py_2()
        .style_when(
            move || !first(),
            |style| {
                style
                    .border_t(ui::HAIRLINE)
                    .border_color(move || nsh_base::theme().border)
            },
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    ui::icon(glyph, ui::IconSize::Md)
                        .text_color(move || nsh_base::theme().muted_foreground),
                )
                .child(
                    view()
                        .flex_grow(1.0)
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .basis(move || px(144.0 * font_scale()))
                        .child(
                            text(title)
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || nsh_base::theme().foreground),
                        )
                        .child(
                            text(tr(kind))
                                .text_xs()
                                .text_color(move || nsh_base::theme().muted_foreground),
                        ),
                )
                .child(view().flex_row().flex_wrap().gap_2().child(actions)),
        )
        .child(details)
}

fn remove_button(name: impl Fn() -> String + 'static, task: Task) -> ButtonElement {
    ui::sized_button(
        Variant::Danger,
        ButtonSize::Sm,
        tr("network.certificates.remove"),
    )
    .accessibility_label(move || Some(SharedString::from(name())))
    .disabled(move || task.busy())
}

fn server_row(
    server: ReadSignal<PinnedServer>,
    first: impl Fn() -> bool + 'static,
    task: Task,
) -> impl IntoElement {
    let store = task.store;
    let name = move || server.with(PinnedServer::name);
    entry(
        first,
        Icon::Globe,
        name,
        "network.certificates.server",
        dynamic(move || {
            view().gap_2().children(server.with(|server| {
                // The only one goes with the server's own button.
                let several = server.pins.len() > 1;
                server
                    .pins
                    .iter()
                    .map(|pin| pin_details(pin, several, task))
                    .collect::<Vec<_>>()
            }))
        }),
        view()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .child(
                ui::sized_button(
                    Variant::Outline,
                    ButtonSize::Sm,
                    tr("network.certificates.view"),
                )
                .accessibility_label(move || {
                    Some(nsh_core::t!("network.certificates.view_named", name = name()).into())
                })
                .on_press(move || {
                    let (host, port) =
                        server.with_untracked(|server| (server.host.clone(), server.port));
                    store.check_certificate(CertificateCheck {
                        servers: vec![review::server_at(store, &host, port)],
                        ..CertificateCheck::default()
                    });
                }),
            )
            .child(
                remove_button(
                    move || nsh_core::t!("network.certificates.remove_named", name = name()),
                    task,
                )
                .on_press(move || {
                    let (host, port) =
                        server.with_untracked(|server| (server.host.clone(), server.port));
                    let title =
                        nsh_core::t!("network.certificates.remove_title", name = untracked(name));
                    task.run(
                        async move {
                            if ui::confirm_destructive(
                                title,
                                "network.certificates.remove_server_detail",
                                "network.certificates.remove_action",
                            )
                            .await?
                            {
                                store.distrust_server(host, port).await?;
                            }
                            Ok(())
                        },
                        |()| {},
                    );
                }),
            ),
    )
}

/// One certificate or key trusted for a server: what it covers, and taking
/// back only this one where there are others.
fn pin_details(pin: &CertificatePin, several: bool, task: Task) -> impl IntoElement + use<> {
    let (label, covers) = match pin.kind {
        PinKind::Certificate => (
            "network.certificate.fingerprint",
            "network.certificates.covers_certificate",
        ),
        PinKind::PublicKey => (
            "network.certificate.key_fingerprint",
            "network.certificates.covers_key",
        ),
    };
    let store = task.store;
    let CertificatePin {
        host, port, sha256, ..
    } = pin.clone();
    let start: String = sha256.chars().take(8).collect();
    view()
        .gap_0p5()
        .child(ui::caption(tr(label)))
        .child(ui::fingerprint(&sha256))
        .child(ui::note(tr(covers)))
        .child(several.then(move || {
            remove_button(
                move || {
                    nsh_core::t!(
                        "network.certificates.remove_pin_named",
                        start = start.as_str()
                    )
                },
                task,
            )
            .self_start()
            .on_press(move || {
                let (host, sha256) = (host.clone(), sha256.clone());
                task.run(
                    async move {
                        if ui::confirm_destructive(
                            nsh_core::t!("network.certificates.remove_pin_title"),
                            "network.certificates.remove_pin_detail",
                            "network.certificates.remove_action",
                        )
                        .await?
                        {
                            store.distrust_pin(host, port, sha256).await?;
                        }
                        Ok(())
                    },
                    |()| {},
                );
            })
        }))
}

fn authority_row(
    authority: ReadSignal<CertificateInfo>,
    first: impl Fn() -> bool + 'static,
    task: Task,
) -> impl IntoElement {
    let store = task.store;
    let name = move || authority.with(|authority| ui::common_name(&authority.subject).to_owned());
    entry(
        first,
        Icon::ShieldCheck,
        name,
        "network.certificates.authority",
        dynamic(move || authority.with(ui::certificate_facts)),
        remove_button(
            move || nsh_core::t!("network.certificates.remove_named", name = name()),
            task,
        )
        .on_press(move || {
            let sha256 = authority.with_untracked(|authority| authority.sha256.clone());
            let title = nsh_core::t!("network.certificates.remove_title", name = untracked(name));
            task.run(
                async move {
                    if ui::confirm_destructive(
                        title,
                        "network.certificates.remove_authority_detail",
                        "network.certificates.remove_action",
                    )
                    .await?
                    {
                        store.distrust_authority(sha256).await?;
                    }
                    Ok(())
                },
                |()| {},
            );
        }),
    )
}

fn authority_dialog(
    store: Store,
    file: Offered,
    offered: Signal<Option<Offered>>,
) -> impl IntoElement {
    let task = Task::new(store);
    let compared = signal(false);
    let close = move || {
        if !task.busy.get_untracked() {
            offered.set(None);
        }
    };
    let Offered { pem, certificates } = file;
    let trust = move || {
        task.run(store.trust_authorities(pem.clone()), move |()| {
            offered.set(None);
        });
    };
    ui::modal(
        tr("network.authority.title"),
        ui::FORM_DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        close,
        view()
            .style_when(ui::is_compact, |style| style.flex_1())
            .child(ui::dialog_title(tr("network.authority.title"), close))
            .child(
                scroll().flex_shrink(1.0).max_h(px(520.0)).child(
                    ui::dialog_body()
                        .gap_4()
                        .child(certificates.iter().fold(ui::form(), |form, certificate| {
                            form.row(ui::certificate_facts(certificate))
                        }))
                        .child(ui::caution(tr("network.authority.risk")))
                        .child(
                            ui::form().row(
                                ui::switch_row(
                                    "network.check.compared",
                                    Some("network.authority.compared_hint"),
                                    move || compared.get(),
                                    move |on| compared.set(on),
                                )
                                .disabled(move || task.busy()),
                            ),
                        )
                        .child(task.error_line()),
                ),
            )
            .child(dialog_actions(
                close,
                move || task.busy(),
                ui::button(Variant::Danger, tr("network.authority.trust"))
                    .busy(move || task.busy())
                    .disabled(move || task.busy() || !compared.get())
                    .on_press(trust),
            )),
    )
}

/// The authorities of a file the person picks; `None` when they pick none.
#[cfg(not(target_arch = "wasm32"))]
async fn pick_authorities(store: Store) -> Result<Option<Offered>, Message> {
    let picked = file_dialog()
        .title(nsh_core::t!("network.authority.add"))
        .filter(FileFilter::new(
            nsh_core::t!("network.authority.format"),
            ["pem", "crt", "cer", "der"],
        ))
        .open_file()
        .await
        .map_err(Message::Unavailable)?;
    let Some(path) = picked else {
        return Ok(None);
    };
    let data = PickedFile::new(path)
        .read(|path| {
            let mut data = Vec::new();
            std::fs::File::open(path)
                .and_then(|file| file.take(FILE_LIMIT).read_to_end(&mut data))
                .map_err(|error| Message::Unavailable(error.to_string()))?;
            Ok::<_, Message>(data)
        })
        .await??;
    let pem = pem(data);
    let certificates = store.read_authorities(&pem)?;
    Ok(Some(Offered { pem, certificates }))
}

#[cfg(target_arch = "wasm32")]
async fn pick_authorities(_: Store) -> Result<Option<Offered>, Message> {
    Err(Message::Label("contacts.tools.picker_unavailable"))
}

/// A certificate file as PEM text; a `.cer` or `.der` is often the bare DER.
fn pem(data: Vec<u8>) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};

    String::from_utf8(data).unwrap_or_else(|error| {
        format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(error.as_bytes())
        )
    })
}
