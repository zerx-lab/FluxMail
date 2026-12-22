//! The explicit review and save step for password-based IMAP and POP3
//! accounts, a new password or token for JMAP ones, and the server fields
//! the dialog that adds an account shares.

use std::{net::IpAddr, rc::Rc};

use fluxmail_proto::{
    Account, Auth, Endpoint, ImapSettings, Pop3Retention, Pop3Settings, Security, ServerSettings,
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, ModalPlacement, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Imap,
    Pop3,
}

impl Protocol {
    fn port(self, security: Security) -> u16 {
        match (self, security) {
            (Self::Imap, Security::Tls) => 993,
            (Self::Imap, _) => 143,
            (Self::Pop3, Security::Tls) => 995,
            (Self::Pop3, _) => 110,
        }
    }
}

fn smtp_port(security: Security) -> u16 {
    if security == Security::Tls { 465 } else { 587 }
}

/// The editable fields, borrowed from either saved settings or discovery.
struct PasswordServers<'a> {
    protocol: Protocol,
    incoming: &'a Endpoint,
    outgoing: &'a Endpoint,
    username: &'a str,
}

fn editable(settings: &ServerSettings) -> Option<PasswordServers<'_>> {
    let (protocol, incoming, outgoing, username) = match settings {
        ServerSettings::Imap(imap) if imap.auth == Auth::Password => (
            Protocol::Imap,
            &imap.incoming,
            &imap.outgoing,
            imap.username.as_str(),
        ),
        ServerSettings::Pop3(pop3) if pop3.auth == Auth::Password => (
            Protocol::Pop3,
            &pop3.incoming,
            &pop3.outgoing,
            pop3.username.as_str(),
        ),
        _ => return None,
    };
    (incoming.security != Security::Plain && outgoing.security != Security::Plain).then_some(
        PasswordServers {
            protocol,
            incoming,
            outgoing,
            username,
        },
    )
}

/// The JMAP sign-in whose password or token the dialog replaces.
fn jmap_secret(settings: &ServerSettings) -> Option<&Auth> {
    match settings {
        ServerSettings::Jmap(jmap) if jmap.auth.takes_secret() => Some(&jmap.auth),
        _ => None,
    }
}

/// The key of the action that gives an account a new password or token in
/// its server settings; `None` where they cannot.
pub(super) fn credential_action(settings: &ServerSettings) -> Option<&'static str> {
    match jmap_secret(settings) {
        Some(Auth::Token) => Some("accounts.auth.token_action"),
        Some(_) => Some("accounts.auth.password_action"),
        None => editable(settings).map(|_| "accounts.auth.password_action"),
    }
}

fn first_discovered(settings: &[ServerSettings]) -> Option<PasswordServers<'_>> {
    settings.iter().filter_map(editable).find(|servers| {
        [servers.incoming, servers.outgoing]
            .into_iter()
            .all(|endpoint| valid_host(&endpoint.host) && endpoint.port != 0)
            && valid_username(servers.username)
    })
}

fn mail_settings(
    protocol: Protocol,
    incoming: Endpoint,
    outgoing: Endpoint,
    username: String,
    original: Option<&ServerSettings>,
) -> ServerSettings {
    let sieve = original.and_then(ServerSettings::sieve).cloned();
    match protocol {
        Protocol::Imap => ServerSettings::Imap(ImapSettings {
            incoming,
            outgoing,
            username,
            auth: Auth::Password,
            sieve,
        }),
        Protocol::Pop3 => ServerSettings::Pop3(Pop3Settings {
            incoming,
            outgoing,
            username,
            auth: Auth::Password,
            retention: match original {
                Some(ServerSettings::Pop3(settings)) => settings.retention,
                _ => Pop3Retention::Keep,
            },
            sieve,
        }),
    }
}

fn valid_host(host: &str) -> bool {
    if host.parse::<IpAddr>().is_ok() {
        return true;
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn valid_username(username: &str) -> bool {
    !username.trim().is_empty() && !username.chars().any(char::is_control)
}

fn valid_port(port: &str) -> Option<u16> {
    let port = port.trim();
    if !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().filter(|&port| port != 0)
}

#[derive(Clone, Copy)]
struct EndpointFields {
    host: Signal<String>,
    port: Signal<String>,
    security: Signal<Security>,
}

impl EndpointFields {
    fn new(endpoint: Option<&Endpoint>, security: Security, port: u16) -> Self {
        Self {
            host: signal(endpoint.map_or_else(String::new, |server| server.host.clone())),
            port: signal(endpoint.map_or(port, |server| server.port).to_string()),
            security: signal(endpoint.map_or(security, |server| server.security)),
        }
    }

    fn prefill(self, endpoint: &Endpoint) {
        self.host.set(endpoint.host.clone());
        self.port.set(endpoint.port.to_string());
        self.security.set(endpoint.security);
    }

    fn read(
        self,
        host_error: &'static str,
        port_error: &'static str,
    ) -> Result<Endpoint, Feedback> {
        let host = self.host.with_untracked(|host| {
            let host = host.trim();
            valid_host(host).then(|| host.to_owned())
        });
        let host = host.ok_or(Feedback::Invalid(host_error))?;
        let port = self.port.with_untracked(|port| valid_port(port));
        let port = port.ok_or(Feedback::Invalid(port_error))?;
        Ok(Endpoint {
            host,
            port,
            security: self.security.get_untracked(),
        })
    }

    fn update_default_port(self, previous: u16, next: u16) {
        if self
            .port
            .with_untracked(|port| valid_port(port) == Some(previous))
        {
            self.port.set(next.to_string());
        }
    }
}

/// A draft of password servers: what the person types, checked on save.
#[derive(Clone, Copy)]
pub(super) struct Fields {
    protocol: Signal<Protocol>,
    incoming: EndpointFields,
    outgoing: EndpointFields,
    username: Signal<String>,
    pub(super) password: Signal<String>,
}

impl Fields {
    fn new(account: &Account, saved: Option<&PasswordServers<'_>>) -> Self {
        Self::with(account.address.as_str(), saved)
    }

    /// Blank servers for an account whose address is still being typed.
    pub(super) fn blank() -> Self {
        Self::with("", None)
    }

    /// Back to blank servers that sign in as `address`; the password stays.
    pub(super) fn reset(self, address: &str) {
        batch(|| {
            self.protocol.set(Protocol::Imap);
            self.incoming.prefill(&Endpoint {
                host: String::new(),
                port: Protocol::Imap.port(Security::Tls),
                security: Security::Tls,
            });
            self.outgoing.prefill(&Endpoint {
                host: String::new(),
                port: smtp_port(Security::StartTls),
                security: Security::StartTls,
            });
            self.username.set(address.to_owned());
        });
    }

    fn with(address: &str, saved: Option<&PasswordServers<'_>>) -> Self {
        Self {
            protocol: signal(saved.map_or(Protocol::Imap, |servers| servers.protocol)),
            incoming: EndpointFields::new(saved.map(|s| s.incoming), Security::Tls, 993),
            outgoing: EndpointFields::new(saved.map(|s| s.outgoing), Security::StartTls, 587),
            username: signal(saved.map_or(address, |servers| servers.username).to_owned()),
            password: signal(String::new()),
        }
    }

    /// Fills in the first usable password servers of `found`; `false` when
    /// there are none and the fields stay as they are.
    pub(super) fn prefill_found(self, found: &[ServerSettings]) -> bool {
        let Some(servers) = first_discovered(found) else {
            return false;
        };
        self.prefill(servers);
        true
    }

    /// Whether `found` has servers [`prefill_found`](Self::prefill_found)
    /// can fill in.
    pub(super) fn can_prefill(found: &[ServerSettings]) -> bool {
        first_discovered(found).is_some()
    }

    /// The hosts the draft names, incoming first (tracked).
    pub(super) fn summary(self) -> String {
        let incoming = self.incoming.host.with(|host| host.trim().to_owned());
        let outgoing = self.outgoing.host.with(|host| host.trim().to_owned());
        format!("{incoming} · {outgoing}")
    }

    /// [`summary`](Self::summary) once both hosts are filled in (tracked).
    pub(super) fn hosts(self) -> Option<String> {
        let filled = |fields: EndpointFields| fields.host.with(|host| !host.trim().is_empty());
        (filled(self.incoming) && filled(self.outgoing)).then(|| self.summary())
    }

    fn prefill(self, servers: PasswordServers<'_>) {
        self.protocol.set(servers.protocol);
        self.incoming.prefill(servers.incoming);
        self.outgoing.prefill(servers.outgoing);
        self.username.set(servers.username.to_owned());
    }

    pub(super) fn read(
        self,
        original: Option<&ServerSettings>,
    ) -> Result<(ServerSettings, String), Feedback> {
        let settings = self.read_servers(original)?;
        let password = self.password.get_untracked();
        if password.is_empty() {
            return Err(Feedback::Invalid("accounts.server.password_error"));
        }
        Ok((settings, password))
    }

    /// The servers alone, for a sign-in that takes no password.
    pub(super) fn read_servers(
        self,
        original: Option<&ServerSettings>,
    ) -> Result<ServerSettings, Feedback> {
        let incoming = self.incoming.read(
            "accounts.server.incoming_host_error",
            "accounts.server.incoming_port_error",
        )?;
        let outgoing = self.outgoing.read(
            "accounts.server.outgoing_host_error",
            "accounts.server.outgoing_port_error",
        )?;
        let username = self
            .username
            .with_untracked(|username| valid_username(username).then(|| username.clone()));
        let username = username.ok_or(Feedback::Invalid("accounts.server.username_error"))?;
        Ok(mail_settings(
            self.protocol.get_untracked(),
            incoming,
            outgoing,
            username,
            original,
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Idle,
    Finding,
    Saving,
}

#[derive(Clone, PartialEq)]
pub(super) enum Feedback {
    Note(&'static str),
    Invalid(&'static str),
}

impl Feedback {
    pub(super) fn text(&self) -> String {
        match self {
            Self::Note(key) | Self::Invalid(key) => nsh_core::t!(*key),
        }
    }
}

pub(super) fn server_settings_dialog(
    store: Store,
    account: ReadSignal<Account>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let original = account.get_untracked();
    let title = tr("accounts.server.title");
    let work = signal(Work::Idle);
    let dismiss = move || {
        if work.get_untracked() != Work::Saving {
            close();
        }
    };
    let saved = original.settings.as_ref().and_then(editable);
    let supported = original.settings.is_none() || saved.is_some();
    let secret = original
        .settings
        .as_ref()
        .and_then(|settings| Some((settings.clone(), jmap_secret(settings)?.clone())));
    let body = if let Some((settings, auth)) = secret {
        credential_form(store, account, original, settings, auth, work, close).into_element()
    } else if !supported {
        ui::dialog_body()
            .gap_3()
            .child(ui::note(original.address.to_string()))
            .child(ui::note(tr("accounts.server.unsupported")))
            .into_element()
    } else {
        let fields = Fields::new(&original, saved.as_ref());
        server_form(store, account, original, fields, work, close).into_element()
    };
    ui::modal(
        title,
        ui::DIALOG_WIDTH,
        ModalPlacement::Center,
        dismiss,
        view()
            .when(supported, |content| {
                content.h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0)))
            })
            .child(ui::dialog_header(title, dismiss))
            .child(body),
    )
}

/// Saves what `read` returns to the account and closes the dialog; a draft
/// that is not ready stays with its `feedback`.
fn save_action(
    store: Store,
    account: ReadSignal<Account>,
    original: Account,
    work: Signal<Work>,
    feedback: Signal<Option<Feedback>>,
    close: impl Fn() + Copy + 'static,
    read: impl Fn(Option<&ServerSettings>) -> Result<(ServerSettings, String), Feedback> + 'static,
) -> Rc<dyn Fn()> {
    Rc::new(move || {
        if work.get_untracked() != Work::Idle {
            return;
        }
        if account.with_untracked(|current| current.settings != original.settings) {
            store.report(
                "notifications.save_servers",
                Message::Label("accounts.server.changed"),
            );
            return;
        }
        let (settings, secret) = match read(original.settings.as_ref()) {
            Ok(draft) => draft,
            Err(error) => {
                feedback.set(Some(error));
                return;
            }
        };
        batch(|| {
            feedback.set(None);
            work.set(Work::Saving);
        });
        let owner = Owner::current();
        let auth = settings.auth();
        store.run_operation(async move {
            match store
                .configure_mail_servers(original.id, settings, secret)
                .await
            {
                Ok(()) if owner.is_live() => close(),
                Ok(()) => {}
                Err(error) => {
                    work.try_set(Work::Idle);
                    store.report("notifications.save_servers", error.refused(&auth));
                }
            }
        });
    })
}

/// The error and the actions, in reach under the dialog's fields.
fn save_footer(
    work: Signal<Work>,
    feedback: Signal<Option<Feedback>>,
    close: impl Fn() + 'static,
    save: Rc<dyn Fn()>,
) -> impl IntoElement {
    ui::dialog_footer(
        view()
            .flex_1()
            .gap_2()
            .child(when(
                move || feedback.with(|value| matches!(value, Some(Feedback::Invalid(_)))),
                move || ui::inline_error(feedback_text(feedback)),
            ))
            .child(
                view()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Ghost, tr("common.cancel"))
                            .disabled(move || work.get() == Work::Saving)
                            .on_press(close),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("accounts.server.save"))
                            .busy(move || work.get() == Work::Saving)
                            .disabled(move || work.get() != Work::Idle)
                            .on_press(move || save()),
                    ),
            ),
    )
}

fn feedback_text(feedback: Signal<Option<Feedback>>) -> impl Fn() -> SharedString + 'static {
    move || {
        SharedString::from(
            feedback.with(|value| value.as_ref().map(Feedback::text).unwrap_or_default()),
        )
    }
}

/// A new password or token for an account whose other `settings` stay.
fn credential_form(
    store: Store,
    account: ReadSignal<Account>,
    original: Account,
    settings: ServerSettings,
    auth: Auth,
    work: Signal<Work>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let (label, hint, missing) = if auth == Auth::Token {
        (
            "accounts.add.token",
            "accounts.server.new_token",
            "accounts.add.token_error",
        )
    } else {
        (
            "accounts.server.password",
            "accounts.server.new_password",
            "accounts.server.password_error",
        )
    };
    let secret = signal(String::new());
    let feedback = signal(None::<Feedback>);
    let address = original.address.to_string();
    let save = save_action(store, account, original, work, feedback, close, move |_| {
        let secret = secret.get_untracked();
        if secret.is_empty() {
            Err(Feedback::Invalid(missing))
        } else {
            Ok((settings.clone(), secret))
        }
    });
    let on_submit = {
        let save = Rc::clone(&save);
        move || save()
    };
    view()
        .child(
            ui::dialog_body()
                .gap_3()
                .child(ui::note(address))
                .child(ui::note(tr(hint)))
                .child(
                    ui::text_field(label, secret)
                        .masked()
                        .auto_focus()
                        .disabled(move || work.get() != Work::Idle)
                        .on_edit(move || feedback.set(None))
                        .on_submit(on_submit),
                ),
        )
        .child(save_footer(work, feedback, close, save))
}

fn server_form(
    store: Store,
    account: ReadSignal<Account>,
    original: Account,
    fields: Fields,
    work: Signal<Work>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let configured = original.settings.is_some();
    let feedback = signal(None::<Feedback>);
    let busy = move || work.get() != Work::Idle;
    let edited = move || feedback.set(None);
    let address = original.address.clone();
    let discover = {
        let address = address.clone();
        move || {
            if work.get_untracked() != Work::Idle {
                return;
            }
            let address = address.clone();
            batch(|| {
                feedback.set(None);
                work.set(Work::Finding);
            });
            let owner = Owner::current();
            store.run_operation(async move {
                match store.discover_server_settings(address).await {
                    Ok(settings) if owner.is_live() => batch(|| {
                        let key = match first_discovered(&settings) {
                            Some(servers) => {
                                fields.prefill(servers);
                                "accounts.server.found"
                            }
                            None => "accounts.server.not_found",
                        };
                        feedback.set(Some(Feedback::Note(key)));
                        work.set(Work::Idle);
                    }),
                    Ok(_) => {}
                    Err(error) => {
                        work.try_set(Work::Idle);
                        store.report("notifications.find_servers", error);
                    }
                }
            });
        }
    };
    let save = save_action(
        store,
        account,
        original,
        work,
        feedback,
        close,
        move |settings| fields.read(settings),
    );
    let on_submit = {
        let save = Rc::clone(&save);
        move || save()
    };
    let is_note = move || feedback.with(|value| matches!(value, Some(Feedback::Note(_))));
    let password_hint = if configured {
        "accounts.server.reenter_password"
    } else {
        "accounts.server.shared_password"
    };
    let form = ui::dialog_body()
        .gap_4()
        .child(ui::note(address.to_string()))
        .child((!configured).then(|| {
            ui::button(Variant::Outline, tr("accounts.server.find"))
                .self_start()
                .busy(move || work.get() == Work::Finding)
                .disabled(busy)
                .on_press(discover)
        }))
        .child(when(is_note, move || ui::note(feedback_text(feedback))))
        .child(server_sections(
            fields,
            configured,
            busy,
            edited,
            view()
                .gap_3()
                .child(
                    ui::text_field("accounts.server.password", fields.password)
                        .masked()
                        .disabled(busy)
                        .on_edit(edited)
                        .on_submit(on_submit),
                )
                .child(ui::note(tr(password_hint))),
        ));
    // The fields scroll; the error and the actions stay in reach under them.
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .keyboard_taps(KeyboardTaps::Handled)
                .child(form),
        )
        .child(save_footer(work, feedback, close, save))
}

/// The incoming server and its protocol (fixed while `protocol_fixed`),
/// the outgoing server, and the sign-in with the username first and
/// `sign_in` under it.
pub(super) fn server_sections(
    fields: Fields,
    protocol_fixed: bool,
    busy: impl Fn() -> bool + Copy + 'static,
    edited: impl Fn() + Copy + 'static,
    sign_in: impl IntoElement,
) -> impl IntoElement {
    let protocol = ui::choice(
        "accounts.server.protocol",
        vec![
            ui::option(Protocol::Imap, "accounts.server.imap"),
            ui::option(Protocol::Pop3, "accounts.server.pop3"),
        ],
        move || fields.protocol.get(),
        move |protocol| {
            let security = fields.incoming.security.get_untracked();
            let previous = fields.protocol.get_untracked().port(security);
            fields
                .incoming
                .update_default_port(previous, protocol.port(security));
            fields.protocol.set(protocol);
            edited();
        },
    )
    .disabled(move || protocol_fixed || busy());
    view()
        .gap_4()
        .child(ui::section(
            tr("accounts.server.incoming"),
            view().gap_3().child(protocol).child(endpoint_fields(
                fields.incoming,
                EndpointRole::Incoming,
                move |security| fields.protocol.get_untracked().port(security),
                busy,
                edited,
            )),
        ))
        .child(ui::section(
            tr("accounts.server.outgoing"),
            endpoint_fields(
                fields.outgoing,
                EndpointRole::Outgoing,
                smtp_port,
                busy,
                edited,
            ),
        ))
        .child(ui::section(
            tr("accounts.server.sign_in"),
            view()
                .gap_3()
                .child(
                    ui::text_field("accounts.server.username", fields.username)
                        .code()
                        .disabled(busy)
                        .on_edit(edited),
                )
                .child(sign_in),
        ))
}

#[derive(Clone, Copy)]
enum EndpointRole {
    Incoming,
    Outgoing,
}

fn endpoint_fields(
    fields: EndpointFields,
    role: EndpointRole,
    default_port: impl Fn(Security) -> u16 + 'static,
    busy: impl Fn() -> bool + Copy + 'static,
    edited: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let (host, port, encryption) = match role {
        EndpointRole::Incoming => (
            "accounts.server.incoming_host",
            "accounts.server.incoming_port",
            "accounts.server.incoming_encryption",
        ),
        EndpointRole::Outgoing => (
            "accounts.server.outgoing_host",
            "accounts.server.outgoing_port",
            "accounts.server.outgoing_encryption",
        ),
    };
    view()
        .gap_3()
        .child(ui::field_row(
            ui::text_field(host, fields.host)
                .code()
                .disabled(busy)
                .on_edit(edited),
            ui::text_field(port, fields.port)
                .code()
                .disabled(busy)
                .on_edit(edited),
        ))
        .child(
            view()
                .gap_1()
                .child(ui::caption(tr("accounts.server.encryption")))
                .child(
                    ui::choice(
                        encryption,
                        vec![
                            ui::option(Security::Tls, "accounts.server.tls"),
                            ui::option(Security::StartTls, "accounts.server.starttls"),
                        ],
                        move || fields.security.get(),
                        move |security| {
                            let previous = default_port(fields.security.get_untracked());
                            fields.update_default_port(previous, default_port(security));
                            fields.security.set(security);
                            edited();
                        },
                    )
                    .disabled(busy),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(host: &str, port: u16, security: Security) -> Endpoint {
        Endpoint {
            host: host.into(),
            port,
            security,
        }
    }

    fn pop_settings() -> ServerSettings {
        ServerSettings::Pop3(Pop3Settings {
            incoming: endpoint("pop.example.net", 995, Security::Tls),
            outgoing: endpoint("smtp.example.net", 587, Security::StartTls),
            username: "ada@example.net".into(),
            auth: Auth::Password,
            retention: Pop3Retention::DeleteAfterDays(14),
            sieve: Some(endpoint("filters.example.net", 4190, Security::StartTls)),
        })
    }

    #[test]
    fn discovery_skips_unsupported_insecure_and_malformed_candidates() {
        let imap = |host: &str, security, auth| {
            ServerSettings::Imap(ImapSettings {
                incoming: endpoint(host, 993, security),
                outgoing: endpoint("smtp.example.net", 465, Security::Tls),
                username: "ada@example.net".into(),
                auth,
                sieve: None,
            })
        };
        let found = [
            ServerSettings::Gmail(Default::default()),
            imap(
                "imap.example.net",
                Security::Tls,
                Auth::OAuth2(fluxmail_proto::OAuthProvider::Google),
            ),
            imap("imap.example.net", Security::Plain, Auth::Password),
            imap("https://imap.example.net", Security::Tls, Auth::Password),
            pop_settings(),
        ];
        let (_, unsupported) = found.split_last().unwrap();
        assert!(first_discovered(unsupported).is_none());
        let chosen = first_discovered(&found).unwrap();
        assert_eq!(chosen.incoming.host, "pop.example.net");
        assert_eq!(chosen.outgoing.port, 587);
    }

    #[test]
    fn editing_pop_keeps_retention_and_sieve_while_new_setup_keeps_mail_on_server() {
        let saved = pop_settings();
        let original = editable(&saved).unwrap();
        let build = |source| {
            mail_settings(
                original.protocol,
                original.incoming.clone(),
                endpoint("smtp2.example.net", 465, Security::Tls),
                original.username.into(),
                source,
            )
        };
        let ServerSettings::Pop3(edited) = build(Some(&saved)) else {
            panic!("expected POP3");
        };
        assert_eq!(edited.outgoing.host, "smtp2.example.net");
        assert_eq!(edited.retention, Pop3Retention::DeleteAfterDays(14));
        assert_eq!(edited.sieve.as_ref(), saved.sieve());
        let ServerSettings::Pop3(new) = build(None) else {
            panic!("expected POP3");
        };
        assert_eq!(new.retention, Pop3Retention::Keep);
        assert_eq!(new.sieve, None);
    }

    #[test]
    fn input_accepts_bare_addresses_and_ports_without_urls_or_embedded_ports() {
        for host in ["mail.example.net", "127.0.0.1", "2001:db8::1", "localhost"] {
            assert!(valid_host(host), "{host}");
        }
        for host in [
            "",
            "https://mail.example.net",
            "mail.example.net:993",
            "mail..example.net",
        ] {
            assert!(!valid_host(host), "{host}");
        }
        assert_eq!(valid_port(" 65535 "), Some(65535));
        for port in ["0", "65536", "+993", "", "SMTP"] {
            assert_eq!(valid_port(port), None, "{port}");
        }
    }
}
