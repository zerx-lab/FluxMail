//! Signing in through an organization's own sign-in server (OAuth 2.0): the
//! person gives its address, and FluxMail reads the rest from it.

use fluxmail_proto::{Auth, CustomOAuth, OAuthProvider, ServerSettings};
use nsh_core::prelude::*;

use crate::{i18n::tr, store::Message, ui};

/// The address `typed` names; a bare host name is taken as `https`. `None`
/// when it is not one, or could pass for another host than it names.
fn issuer_address(typed: &str) -> Option<String> {
    let typed = typed.trim();
    let address = if typed.contains("://") {
        typed.to_owned()
    } else {
        format!("https://{typed}")
    };
    let misleads = |ch: char| ch.is_whitespace() || matches!(ch, '@' | '\\');
    (!issuer_host(&address)?.is_empty() && !address.contains(misleads)).then_some(address)
}

/// The host (and port) of an `https` address.
fn issuer_host(address: &str) -> Option<&str> {
    address
        .strip_prefix("https://")?
        .split(['/', '?', '#'])
        .next()
}

/// What the person says about the sign-in server.
#[derive(Clone, Copy)]
pub(in crate::pages) struct Organization {
    /// Whether the account signs in this way rather than with a password.
    pub(in crate::pages) chosen: Signal<bool>,
    issuer: Signal<String>,
    client_id: Signal<String>,
    client_secret: Signal<String>,
}

impl Organization {
    pub(in crate::pages) fn new() -> Self {
        Self {
            chosen: signal(false),
            issuer: signal(String::new()),
            client_id: signal(String::new()),
            client_secret: signal(String::new()),
        }
    }

    /// The address to ask.
    pub(in crate::pages) fn issuer(self) -> Result<String, Message> {
        self.issuer
            .with_untracked(|issuer| issuer_address(issuer))
            .ok_or(Message::Label("accounts.organization.issuer_error"))
    }

    /// The host the person will sign in at, once one is typed (tracked).
    fn host(self) -> Option<String> {
        let address = self.issuer.with(|issuer| issuer_address(issuer))?;
        issuer_host(&address).map(str::to_owned)
    }

    /// Forgets the secret, for an account that signs in another way.
    pub(in crate::pages) fn forget_secret(self) {
        self.client_secret.set(String::new());
    }

    /// `server` with the app's registration there. One that registers apps
    /// by itself needs no client ID.
    pub(in crate::pages) fn register(
        self,
        mut server: CustomOAuth,
    ) -> Result<CustomOAuth, Message> {
        let typed = |field: Signal<String>| field.with_untracked(|text| text.trim().to_owned());
        let client_id = typed(self.client_id);
        if client_id.is_empty() && server.registration_endpoint.is_none() {
            return Err(Message::Label("accounts.organization.client_missing"));
        }
        server.client_id = client_id;
        server.client_secret = Some(typed(self.client_secret)).filter(|secret| !secret.is_empty());
        Ok(server)
    }
}

/// `settings` signing in at `server` instead of with a password.
pub(in crate::pages) fn signed_in_at(
    mut settings: ServerSettings,
    server: CustomOAuth,
) -> ServerSettings {
    let auth = Auth::OAuth2(OAuthProvider::Custom(Box::new(server)));
    match &mut settings {
        ServerSettings::Imap(imap) => imap.auth = auth,
        ServerSettings::Pop3(pop3) => pop3.auth = auth,
        ServerSettings::Jmap(jmap) => jmap.auth = auth,
        ServerSettings::Gmail(_) | ServerSettings::Graph(_) => {}
    }
    settings
}

/// Where the sign-in and the mail go, before anything is sent there.
fn destinations(
    organization: Organization,
    mail_servers: impl Fn() -> Option<String> + 'static,
) -> impl IntoElement {
    let or_missing = |value: Option<String>| {
        value.unwrap_or_else(|| nsh_core::t!("accounts.organization.not_filled"))
    };
    ui::form()
        .row(
            ui::setting(tr("accounts.organization.signs_in_at"))
                .control(ui::note(move || or_missing(organization.host()))),
        )
        .row(
            ui::setting(tr("accounts.organization.mail_servers"))
                .control(ui::note(move || or_missing(mail_servers()))),
        )
}

/// The fields that take the password's place, and the servers the account
/// will connect to: `mail_servers` are those of its mail, once known.
pub(in crate::pages) fn organization_fields(
    organization: Organization,
    mail_servers: impl Fn() -> Option<String> + 'static,
    busy: impl Fn() -> bool + Copy + 'static,
    edited: impl Fn() + Copy + 'static,
    submit: impl Fn() + Clone + 'static,
) -> impl IntoElement {
    view()
        .gap_3()
        .child(ui::note(tr("accounts.organization.hint")))
        .child(
            ui::text_field("accounts.organization.issuer", organization.issuer)
                .code()
                .placeholder("accounts.organization.issuer_placeholder")
                .auto_focus()
                .disabled(busy)
                .on_edit(edited)
                .on_submit(submit.clone()),
        )
        .child(
            ui::text_field("accounts.organization.client_id", organization.client_id)
                .code()
                .optional()
                .disabled(busy)
                .on_edit(edited)
                .on_submit(submit.clone()),
        )
        .child(
            ui::text_field(
                "accounts.organization.client_secret",
                organization.client_secret,
            )
            .optional()
            .masked()
            .disabled(busy)
            .on_edit(edited)
            .on_submit(submit),
        )
        .child(ui::note(tr("accounts.organization.client_hint")))
        .child(destinations(organization, mail_servers))
}

#[cfg(test)]
mod tests {
    use super::{issuer_address, issuer_host};

    #[test]
    fn the_sign_in_server_shown_is_the_one_asked() {
        for (typed, host) in [
            ("login.example.net", Some("login.example.net")),
            (
                " https://login.example.net:8443/realms/a?b#c ",
                Some("login.example.net:8443"),
            ),
            ("", None),
            ("https:///realms", None),
            ("http://login.example.net", None),
            ("login.example.net evil", None),
            ("https://login.example.net@evil.example", None),
            ("https://evil.example\\@login.example.net", None),
        ] {
            let address = issuer_address(typed);
            assert_eq!(address.as_deref().and_then(issuer_host), host, "{typed}");
        }
    }
}
