//! A proxy as it is typed: the same fields for the app and for an account.

use fluxmail_proto::{NewProxy, Proxy, ProxyKind, ProxyLogin};
use nsh_core::prelude::*;

use crate::{i18n::tr, store::Message, ui};

const KINDS: [(ProxyKind, &str); 4] = [
    (ProxyKind::Socks5, "network.proxy.kind.socks5"),
    (ProxyKind::HttpConnect, "network.proxy.kind.http"),
    (ProxyKind::Https, "network.proxy.kind.https"),
    (ProxyKind::Socks4, "network.proxy.kind.socks4"),
];

fn kind_key(kind: ProxyKind) -> &'static str {
    KINDS
        .iter()
        .find(|(known, _)| *known == kind)
        .map_or("network.proxy.kind.socks5", |(_, key)| key)
}

#[derive(Clone, Copy)]
pub(super) struct ProxyDraft {
    /// What is in force, without its password: that is never read back.
    saved: Signal<Option<Proxy>>,
    kind: Signal<ProxyKind>,
    host: Signal<String>,
    port: Signal<String>,
    username: Signal<String>,
    password: Signal<String>,
}

impl ProxyDraft {
    pub(super) fn new(saved: Option<Proxy>) -> Self {
        let draft = Self {
            saved: signal(None),
            kind: signal(ProxyKind::Socks5),
            host: signal(String::new()),
            port: signal(String::new()),
            username: signal(String::new()),
            password: signal(String::new()),
        };
        draft.reset(saved);
        draft
    }

    /// Shows `saved` in place of what was typed.
    fn reset(self, saved: Option<Proxy>) {
        batch(|| {
            let (kind, host, port, username) = saved.as_ref().map_or_else(
                || (ProxyKind::Socks5, String::new(), String::new(), None),
                |proxy| {
                    (
                        proxy.kind,
                        proxy.host.clone(),
                        proxy.port.to_string(),
                        proxy.username.clone(),
                    )
                },
            );
            self.kind.set(kind);
            self.host.set(host);
            self.port.set(port);
            self.username.set(username.unwrap_or_default());
            self.password.set(String::new());
            self.saved.set(saved);
        });
    }

    /// Takes over what the engine holds now; edits under way stay.
    pub(super) fn follow(self, saved: Option<Proxy>) {
        if untracked(|| self.changed()) {
            self.saved.set(saved);
        } else {
            self.reset(saved);
        }
    }

    /// `proxy` was accepted: the fields hold no edits any more.
    pub(super) fn accept(self, proxy: &NewProxy) {
        self.reset(Some(Proxy {
            kind: proxy.kind,
            host: proxy.host.clone(),
            port: proxy.port,
            username: proxy.login.as_ref().map(|login| login.username.clone()),
        }));
    }

    /// Whether the fields differ from what is in force (tracked).
    pub(super) fn changed(self) -> bool {
        if self.password.with(|password| !password.is_empty()) {
            return true;
        }
        self.saved.with(|saved| match saved {
            Some(saved) => {
                self.kind.get() != saved.kind
                    || self.host.with(|host| host.trim() != saved.host)
                    || self.port.with(|port| port.trim() != saved.port.to_string())
                    || self
                        .username
                        .with(|name| name.trim() != saved.username.as_deref().unwrap_or_default())
            }
            None => [self.host, self.port, self.username]
                .into_iter()
                .any(|field| field.with(|text| !text.trim().is_empty())),
        })
    }

    /// The proxy to set; `None` when the one in force stays as it is.
    pub(super) fn read(self) -> Result<Option<NewProxy>, Message> {
        untracked(|| {
            if self.saved.with(Option::is_some) && !self.changed() {
                return Ok(None);
            }
            let kind = self.kind.get();
            let host = self.host.with(|host| host.trim().to_owned());
            if host.is_empty() {
                return Err(Message::Label("network.proxy.host_missing"));
            }
            let port = self
                .port
                .with(|port| port.trim().parse::<u16>())
                .ok()
                .filter(|port| *port > 0)
                .ok_or(Message::Label("network.proxy.port_invalid"))?;
            let username = self.username.with(|name| name.trim().to_owned());
            let password = if kind == ProxyKind::Socks4 {
                String::new()
            } else {
                self.password.get()
            };
            let login = match (username.is_empty(), password.is_empty()) {
                (true, true) => None,
                (true, false) => return Err(Message::Label("network.proxy.username_missing")),
                (false, true) if kind != ProxyKind::Socks4 => {
                    return Err(Message::Label("network.proxy.password_missing"));
                }
                (false, _) => Some(ProxyLogin { username, password }),
            };
            Ok(Some(NewProxy {
                kind,
                host,
                port,
                login,
            }))
        })
    }

    pub(super) fn fields(
        self,
        busy: impl Fn() -> bool + Copy + 'static,
        submit: impl Fn() + Copy + 'static,
    ) -> impl IntoElement {
        let kind = self.kind;
        let trigger = ui::dropdown_field_trigger(
            move || SharedString::from(nsh_core::t!(kind_key(kind.get()))),
            tr("network.proxy.kind"),
            move || !busy(),
        );
        view()
            .gap_4()
            .child(
                view()
                    .gap_1()
                    .child(ui::caption(tr("network.proxy.kind")))
                    .child(
                        ui::menu(trigger, false).children(
                            KINDS
                                .into_iter()
                                .map(|(option, key)| {
                                    ui::check_menu_item(
                                        tr(key),
                                        move || kind.get() == option,
                                        move || kind.set(option),
                                    )
                                })
                                .collect::<Vec<_>>(),
                        ),
                    ),
            )
            .child(ui::field_row(
                ui::text_field("network.proxy.host", self.host)
                    .code()
                    .placeholder("network.proxy.host_example")
                    .disabled(busy)
                    .on_submit(submit),
                ui::text_field("network.proxy.port", self.port)
                    .disabled(busy)
                    .on_submit(submit),
            ))
            .child(
                ui::text_field("network.proxy.username", self.username)
                    .code()
                    .optional()
                    .disabled(busy)
                    .on_submit(submit),
            )
            // SOCKS4 knows a user name only.
            .child(when(
                move || kind.get() != ProxyKind::Socks4,
                move || {
                    ui::text_field("network.proxy.password", self.password)
                        .optional()
                        .masked()
                        .placeholder_value(move || {
                            let kept = self.saved.with(|saved| {
                                saved.as_ref().is_some_and(|proxy| {
                                    proxy.username.is_some() && proxy.kind != ProxyKind::Socks4
                                })
                            });
                            if kept {
                                nsh_core::t!("network.proxy.password_kept")
                            } else {
                                String::new()
                            }
                        })
                        .disabled(busy)
                        .on_submit(submit)
                },
            ))
    }
}
