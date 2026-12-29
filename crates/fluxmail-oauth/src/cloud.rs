//! Sign-ins at Google and Microsoft through FluxMail's own service, which is
//! the client they know and has the secret they ask for.
//!
//! A mailbox the person shares between their devices has its refresh token
//! kept by the service; this device gets access tokens, and keeps the name of
//! the grant ([`HANDLE`]) where a refresh token of its own would be. Any other
//! mailbox needs no FluxMail account: this device keeps the refresh token
//! ([`LONE`]) and sends it along for every access token, and the service
//! stores nothing. Either way the browser comes back to a listener here, with
//! a ticket that only this device can turn into the grant.

use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use fluxmail_engine::{
    AuthError, AuthErrorKind, Authorizer, ClientRegistration, Clock, Grant, Interrupt,
    PendingDevice, PendingGrant, Refreshed, TokenPurpose,
};
use fluxmail_net::Network;
use fluxmail_proto::{CustomOAuth, OAuthProvider};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::authorizer::token_of;
use crate::error::invalid;
use crate::http::Http;
use crate::loopback::{self, Loopback};
use crate::pkce::random_state;
use crate::way_back::WayBack;

/// How the name of a grant at the service begins. No provider's refresh token
/// looks like it.
const HANDLE: &str = "fluxmail-cloud:";

/// What a refresh token of this device's own begins with when only the
/// service can use it. The mailbox's address, a space and the token follow.
const LONE: &str = "fluxmail-lone:";

fn lone_grant(address: &str, refresh_token: &str) -> String {
    format!("{LONE}{address} {refresh_token}")
}

/// The address and the refresh token of a [`lone_grant`].
fn parse_lone(grant: &str) -> Option<(&str, &str)> {
    grant.strip_prefix(LONE)?.rsplit_once(' ')
}

/// Reads this device's token of the FluxMail account, if it is signed in.
type Session = dyn Fn() -> Result<Option<String>, String> + Send + Sync;

/// The person's FluxMail account as far as sign-ins go, and which mailboxes
/// they share through it.
pub struct CloudMailboxes {
    /// Without a trailing slash.
    url: String,
    session: Box<Session>,
    /// The mailboxes that are not shared; `None` while none is.
    left_out: RwLock<Option<Vec<String>>>,
}

impl CloudMailboxes {
    /// The service at `url`. Nothing is shared until [`share`](Self::share).
    pub fn new(
        url: impl Into<String>,
        session: impl Fn() -> Result<Option<String>, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            url: url.into(),
            session: Box::new(session),
            left_out: RwLock::new(None),
        }
    }

    /// Shares every mailbox but those `left_out`, or with `None` no mailbox.
    /// It decides about sign-ins from now on; those there are stay as they
    /// are.
    pub fn share(&self, left_out: Option<Vec<String>>) {
        *self
            .left_out
            .write()
            .unwrap_or_else(PoisonError::into_inner) = left_out;
    }

    fn shares(&self, address: &str) -> bool {
        self.left_out
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|left_out| {
                !left_out
                    .iter()
                    .any(|other| other.eq_ignore_ascii_case(address))
            })
    }
}

/// Signs mailboxes at Google and Microsoft in through the service, and
/// everything else through an authorizer of this device's own.
pub struct CloudAuthorizer {
    own: Box<dyn Authorizer>,
    service: Service,
}

impl CloudAuthorizer {
    pub fn new(
        own: Box<dyn Authorizer>,
        network: &Network,
        mailboxes: Arc<CloudMailboxes>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        // A development build has the service on its own machine.
        let https_only = !mailboxes.url.starts_with("http://127.0.0.1:");
        Self {
            own,
            service: Service {
                http: Http::new(network, https_only),
                mailboxes,
                clock,
            },
        }
    }
}

impl Authorizer for CloudAuthorizer {
    fn begin(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        if let Some(name) = provider_name(provider)
            && let Some(address) = login_hint.map(str::trim)
        {
            let error = match self.service.begin(name, purpose, address) {
                Ok(pending) => return Ok(Box::new(pending)),
                Err(error) => error,
            };
            // Who builds FluxMail can have given it a client of its own.
            log::warn!("cannot sign in through FluxMail's service: {error}");
            return self
                .own
                .begin(provider, purpose, login_hint)
                .map_err(|own| match own.kind {
                    AuthErrorKind::NotConfigured => error,
                    _ => own,
                });
        }
        self.own.begin(provider, purpose, login_hint)
    }

    fn refresh(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        if let Some(id) = refresh_token.strip_prefix(HANDLE) {
            return self.service.refresh(id, purpose);
        }
        match (provider_name(provider), parse_lone(refresh_token)) {
            (Some(name), Some((address, token))) => {
                self.service.refresh_lone(name, purpose, address, token)
            }
            _ => self.own.refresh(provider, purpose, refresh_token),
        }
    }

    fn held(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        address: &str,
    ) -> Result<Option<String>, AuthError> {
        match provider_name(provider) {
            Some(name) if self.service.mailboxes.shares(address) => {
                self.service.held(name, purpose, address)
            }
            _ => Ok(None),
        }
    }

    fn begin_device(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
    ) -> Result<Box<dyn PendingDevice>, AuthError> {
        self.own.begin_device(provider, purpose)
    }

    /// A grant at the service is not this device's to end: the others use it.
    fn revoke(&self, provider: &OAuthProvider, refresh_token: &str) -> Result<(), AuthError> {
        if refresh_token.starts_with(HANDLE) {
            return Ok(());
        }
        match (provider_name(provider), parse_lone(refresh_token)) {
            (Some(name), Some((address, token))) => self.service.revoke_lone(name, address, token),
            _ => self.own.revoke(provider, refresh_token),
        }
    }

    fn discover(&self, issuer: &str) -> Result<CustomOAuth, AuthError> {
        self.own.discover(issuer)
    }

    fn register_client(&self, provider: &CustomOAuth) -> Result<ClientRegistration, AuthError> {
        self.own.register_client(provider)
    }
}

/// The service's name of a provider it can sign in with.
fn provider_name(provider: &OAuthProvider) -> Option<&'static str> {
    match provider {
        OAuthProvider::Google => Some("google"),
        OAuthProvider::Microsoft => Some("microsoft"),
        _ => None,
    }
}

fn purpose_name(purpose: TokenPurpose) -> &'static str {
    match purpose {
        TokenPurpose::Mail => "mail",
        TokenPurpose::GmailPubSub => "gmail_pubsub",
        TokenPurpose::Graph => "graph",
        TokenPurpose::GraphContacts => "graph_contacts",
    }
}

/// Which of a mailbox's grants serves `purpose`. Microsoft's for Outlook's
/// servers and for Graph are apart.
fn resource_name(purpose: TokenPurpose) -> &'static str {
    match purpose {
        TokenPurpose::Mail | TokenPurpose::GmailPubSub => "mail",
        TokenPurpose::Graph | TokenPurpose::GraphContacts => "graph",
    }
}

#[derive(Clone)]
struct Service {
    mailboxes: Arc<CloudMailboxes>,
    http: Http,
    clock: Arc<dyn Clock>,
}

#[derive(Deserialize)]
struct Page {
    url: String,
    /// What claims the grant of a mailbox that is not shared.
    key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Access {
    access_token: String,
    /// Seconds from now.
    expires_in: i64,
}

#[derive(Deserialize)]
struct Claimed {
    #[serde(flatten)]
    access: Access,
    id: String,
    email: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoneClaimed {
    #[serde(flatten)]
    access: Access,
    refresh_token: String,
    email: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoneAccess {
    #[serde(flatten)]
    access: Access,
    /// Replaces the one it was asked with.
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct Mailboxes {
    mailboxes: Vec<Mailbox>,
}

#[derive(Deserialize)]
struct Mailbox {
    id: String,
    provider: String,
    resource: String,
    address: String,
}

#[derive(Deserialize)]
struct Refusal {
    error: Refused,
}

#[derive(Deserialize)]
struct Refused {
    code: String,
}

impl Service {
    fn begin(
        &self,
        provider: &str,
        purpose: TokenPurpose,
        address: &str,
    ) -> Result<Pending, AuthError> {
        let state = random_state()?;
        let (loopback, listening) = Loopback::start(state.clone(), None, loopback::bind)?;
        let asked = json!({
            "provider": provider,
            "purpose": purpose_name(purpose),
            "address": address,
            "returnTo": format!("http://{listening}/"),
            "state": state,
        });
        let shared = if self.mailboxes.shares(address) {
            match self.call("/authorize", Some(&asked)) {
                // Signed out of the FluxMail account, which mail can do without.
                Err(error) if error.kind == AuthErrorKind::Denied => None,
                answer => Some(answer?),
            }
        } else {
            None
        };
        let page: Page = match shared {
            Some(page) => page,
            None => self.call_lone("authorize", &asked)?,
        };
        // The system opens it, whatever it is.
        if !page.url.starts_with("https://") {
            return Err(invalid("the sign-in page is not an https address"));
        }
        Ok(Pending {
            service: self.clone(),
            url: page.url,
            address: address.to_owned(),
            key: page.key,
            back: WayBack::new(loopback, state),
        })
    }

    fn claim(&self, ticket: &str) -> Result<Grant, AuthError> {
        let claimed: Claimed = self.call("/claim", Some(&json!({ "ticket": ticket })))?;
        Ok(Grant {
            refresh_token: format!("{HANDLE}{}", claimed.id),
            token: token_of(
                self.clock.as_ref(),
                claimed.access.access_token,
                claimed.access.expires_in,
            ),
            email: Some(claimed.email),
        })
    }

    fn claim_lone(&self, ticket: &str, key: &str, address: &str) -> Result<Grant, AuthError> {
        let claimed: LoneClaimed =
            self.call_lone("claim", &json!({ "ticket": ticket, "key": key }))?;
        Ok(Grant {
            refresh_token: lone_grant(address, &claimed.refresh_token),
            token: token_of(
                self.clock.as_ref(),
                claimed.access.access_token,
                claimed.access.expires_in,
            ),
            email: Some(claimed.email),
        })
    }

    fn refresh_lone(
        &self,
        provider: &str,
        purpose: TokenPurpose,
        address: &str,
        refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        let LoneAccess {
            access,
            refresh_token,
        } = self.call_lone(
            "token",
            &json!({
                "provider": provider,
                "purpose": purpose_name(purpose),
                "refreshToken": refresh_token,
            }),
        )?;
        Ok(Refreshed {
            token: token_of(self.clock.as_ref(), access.access_token, access.expires_in),
            refresh_token: refresh_token.map(|token| lone_grant(address, &token)),
        })
    }

    fn revoke_lone(
        &self,
        provider: &str,
        address: &str,
        refresh_token: &str,
    ) -> Result<(), AuthError> {
        self.call_lone::<Value>(
            "revoke",
            &json!({ "provider": provider, "address": address, "refreshToken": refresh_token }),
        )
        .map(drop)
    }

    fn refresh(&self, id: &str, purpose: TokenPurpose) -> Result<Refreshed, AuthError> {
        let access: Access = self.call(
            "/token",
            Some(&json!({ "id": id, "purpose": purpose_name(purpose) })),
        )?;
        Ok(Refreshed {
            token: token_of(self.clock.as_ref(), access.access_token, access.expires_in),
            refresh_token: None,
        })
    }

    fn held(
        &self,
        provider: &str,
        purpose: TokenPurpose,
        address: &str,
    ) -> Result<Option<String>, AuthError> {
        let Mailboxes { mailboxes } = self.call("", None)?;
        Ok(mailboxes
            .into_iter()
            .find(|mailbox| {
                mailbox.provider == provider
                    && mailbox.resource == resource_name(purpose)
                    && mailbox.address.eq_ignore_ascii_case(address)
            })
            .map(|mailbox| format!("{HANDLE}{}", mailbox.id)))
    }

    /// Asks the service about the shared mailboxes, as this device of the
    /// person's: posts `body`, or gets without one.
    fn call<T: DeserializeOwned>(&self, path: &str, body: Option<&Value>) -> Result<T, AuthError> {
        let session = (self.mailboxes.session)()
            .map_err(|error| {
                AuthError::new(
                    AuthErrorKind::Unreachable,
                    format!("cannot read the sign-in to the FluxMail account: {error}"),
                )
            })?
            .ok_or_else(|| {
                AuthError::new(
                    AuthErrorKind::Denied,
                    "this device is not signed in to the FluxMail account",
                )
            })?;
        self.ask(&format!("mailboxes{path}"), Some(&session), body)
    }

    /// Asks the service without a FluxMail account.
    fn call_lone<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T, AuthError> {
        self.ask(&format!("signins/{path}"), None, Some(body))
    }

    fn ask<T: DeserializeOwned>(
        &self,
        path: &str,
        session: Option<&str>,
        body: Option<&Value>,
    ) -> Result<T, AuthError> {
        let url = format!("{}/api/client/v1/{path}", self.mailboxes.url);
        let (status, answer) = self.http.json(&url, session, body)?;
        if status.is_success() {
            return serde_json::from_slice(&answer).map_err(|error| {
                invalid(format!("FluxMail's service answered nonsense: {error}"))
            });
        }
        let code = serde_json::from_slice::<Refusal>(&answer)
            .map(|refusal| refusal.error.code)
            .unwrap_or_default();
        let kind = match (status.as_u16(), code.as_str()) {
            (_, "wrong_address") => AuthErrorKind::WrongAddress,
            // This device, or the mailbox, has to be signed in again.
            (401 | 409, _) => AuthErrorKind::Denied,
            (400, _) => AuthErrorKind::Invalid,
            (404, _) => AuthErrorKind::NotConfigured,
            _ => AuthErrorKind::Unreachable,
        };
        Err(AuthError::new(
            kind,
            format!("FluxMail's service answered {status} {code}"),
        ))
    }
}

/// A sign-in under way.
struct Pending {
    service: Service,
    url: String,
    address: String,
    /// Claims a grant this device will keep. The service keeps it without.
    key: Option<String>,
    back: WayBack,
}

impl Pending {
    fn claim(&self, ticket: &str) -> Result<Grant, AuthError> {
        match &self.key {
            Some(key) => self.service.claim_lone(ticket, key, &self.address),
            None => self.service.claim(ticket),
        }
    }
}

impl PendingGrant for Pending {
    fn url(&self) -> &str {
        &self.url
    }

    fn wait(&mut self, timeout: Duration) -> Result<Grant, AuthError> {
        let ticket = self.back.wait(timeout)?;
        self.claim(&ticket)
    }

    fn complete(&mut self, redirect_url: &str) -> Result<Grant, AuthError> {
        let ticket = self.back.complete(redirect_url)?;
        self.claim(&ticket)
    }

    fn is_open(&self) -> bool {
        self.back.is_open()
    }

    fn interrupter(&self) -> Arc<dyn Interrupt> {
        self.back.interrupter()
    }
}

#[cfg(test)]
mod tests;
