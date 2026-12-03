//! [`OAuthAuthorizer`]: the authorization code flow with PKCE and a loopback
//! or app-claimed redirect (RFC 6749 section 4.1, RFC 7636, RFC 8252), the
//! device authorization grant (RFC 8628), refresh tokens, and the metadata
//! of a custom provider's authorization server (RFC 8414).

use std::borrow::Cow;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{
    AuthError, AuthErrorKind, Authorizer, ClientRegistration, Clock, Grant, Interrupt,
    PendingDevice, PendingGrant, Refreshed, Token, TokenPurpose, is_https_endpoint, metadata_urls,
    parse_metadata,
};
use fluxmail_net::Network;
use fluxmail_proto::{CustomOAuth, OAuthClientAuth, OAuthProvider};

use crate::assertion::ASSERTION_TYPE;
use crate::device::Device;
use crate::error::{from_provider, invalid};
use crate::http::{Http, Reply};
use crate::loopback::{self, Arrival, Bind, Loopback};
use crate::pkce::{Pkce, random_state};
use crate::provider::{self, Spec};
use crate::revoke::Request;
use crate::{id_token, identity, redirect, register};

/// The app's registration with one provider, made in the provider's
/// developer console.
#[derive(Clone, PartialEq, Eq)]
pub struct ClientConfig {
    pub client_id: String,
    /// Google's and Yahoo's console issue a secret even for installed apps
    /// (which cannot keep it secret) and want it with every token request.
    /// Microsoft's public clients have none.
    pub client_secret: Option<String>,
    /// The redirect address the registration has on record.
    pub redirect: Redirect,
}

/// Where a provider sends the browser back to once the person has decided.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Redirect {
    /// A listener of the app's own on a free port of the loopback interface
    /// (RFC 8252 section 7.3). The providers' installed-app registrations
    /// accept any port.
    #[default]
    Loopback,
    /// A loopback listener on exactly this port, for a provider that matches
    /// the whole registered address, port included (Yandex).
    LoopbackPort(NonZeroU16),
    /// An address the registration names and the host app catches itself: a
    /// private-use scheme or a claimed `https` address (RFC 8252 sections 7.1
    /// and 7.2). There is no listener: the host passes what it caught to
    /// [`PendingGrant::complete`].
    Uri(String),
}

impl fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientConfig")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("redirect", &self.redirect)
            .finish()
    }
}

/// The providers the app can sign in with: one entry per provider whose
/// developer console the app is registered in. A provider left `None` fails
/// with [`AuthErrorKind::NotConfigured`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OAuthClients {
    pub google: Option<ClientConfig>,
    pub microsoft: Option<ClientConfig>,
    /// The Microsoft Entra tenant to sign in against: `common` (the default
    /// when `None`: work, school and personal accounts), `organizations`,
    /// `consumers`, a tenant id or a verified domain.
    pub microsoft_tenant: Option<String>,
    pub yahoo: Option<ClientConfig>,
    /// AOL has its own developer console: a registration of its own, not
    /// Yahoo's.
    pub aol: Option<ClientConfig>,
    pub yandex: Option<ClientConfig>,
    pub fastmail: Option<ClientConfig>,
}

/// An [`Authorizer`] speaking to Google, Microsoft, Yahoo, AOL, Yandex and
/// Fastmail over HTTPS.
pub struct OAuthAuthorizer {
    clients: OAuthClients,
    clock: Arc<dyn Clock>,
    http: Http,
    /// How the redirect listener's socket is bound.
    bind: Bind,
    /// The fake server of a test, standing in for every endpoint of every
    /// provider.
    #[cfg(test)]
    fake: Option<String>,
    /// Where device authorization requests go instead of the provider's endpoint.
    #[cfg(test)]
    device_url: Option<String>,
}

impl OAuthAuthorizer {
    /// An authorizer for `clients`. `clock` dates the access tokens: the
    /// expiry of a [`Token`] is `clock.now()` plus the lifetime the provider
    /// grants. Token requests go through `network`; the loopback listener
    /// that receives the browser's redirect does not.
    pub fn new(clients: OAuthClients, network: &Network, clock: Arc<dyn Clock>) -> Self {
        Self {
            clients,
            clock,
            http: Http::new(network, true),
            bind: loopback::bind,
            #[cfg(test)]
            fake: None,
            #[cfg(test)]
            device_url: None,
        }
    }

    /// An authorizer whose requests all go to the plain-http `server` (a
    /// fake on loopback, as `http://host:port`) whichever provider they are
    /// for: `/token`, `/revoke` and `/identity`.
    #[cfg(test)]
    pub(crate) fn with_fake_server(
        clients: OAuthClients,
        clock: Arc<dyn Clock>,
        server: String,
    ) -> Self {
        Self {
            clients,
            clock,
            http: Http::new(&Network::new(), false),
            bind: loopback::bind,
            fake: Some(server),
            device_url: None,
        }
    }

    /// Sends device authorization requests to a plain-http `device_url`.
    #[cfg(test)]
    pub(crate) fn with_device_url(mut self, device_url: String) -> Self {
        self.device_url = Some(device_url);
        self
    }

    /// Binds the redirect listener with `bind`.
    #[cfg(test)]
    pub(crate) fn with_bind(mut self, bind: Bind) -> Self {
        self.bind = bind;
        self
    }

    /// The registration to sign in to `provider` with: the app's, or for a
    /// custom provider the one the person gave with it.
    fn client(&self, provider: &OAuthProvider) -> Result<Cow<'_, ClientConfig>, AuthError> {
        let client = match provider {
            OAuthProvider::Google => &self.clients.google,
            OAuthProvider::Microsoft => &self.clients.microsoft,
            OAuthProvider::Yahoo => &self.clients.yahoo,
            OAuthProvider::Aol => &self.clients.aol,
            OAuthProvider::Yandex => &self.clients.yandex,
            OAuthProvider::Fastmail => &self.clients.fastmail,
            OAuthProvider::Custom(custom) => {
                return custom_client(provider, custom).map(Cow::Owned);
            }
        };
        client
            .as_ref()
            .filter(|client| !client.client_id.is_empty())
            .map(Cow::Borrowed)
            .ok_or_else(|| {
                AuthError::new(
                    AuthErrorKind::NotConfigured,
                    format!("this app has no {} OAuth client", provider::name(provider)),
                )
            })
    }

    /// The Microsoft Entra tenant to sign in against.
    fn tenant(&self) -> &str {
        self.clients
            .microsoft_tenant
            .as_deref()
            .map(str::trim)
            .filter(|tenant| !tenant.is_empty())
            .unwrap_or("common")
    }

    fn spec(&self, provider: &OAuthProvider, purpose: TokenPurpose) -> Result<Spec, AuthError> {
        let spec = provider::spec(provider, purpose, self.tenant())?;
        #[cfg(test)]
        let spec = self.redirect_to_fake(spec);
        Ok(spec)
    }

    /// What catches the redirect, and the address the provider is told to
    /// send the browser to.
    fn catch_redirect(
        &self,
        provider: &OAuthProvider,
        client: &ClientConfig,
        spec: &Spec,
        state: &str,
    ) -> Result<(Loopback, String), AuthError> {
        let port = match &client.redirect {
            Redirect::Uri(uri) => {
                return Ok((
                    Loopback::detached(),
                    registered_uri(provider, uri)?.to_owned(),
                ));
            }
            Redirect::Loopback => None,
            Redirect::LoopbackPort(port) => Some(*port),
        };
        let (loopback, listening) = Loopback::start(state.to_owned(), port, self.bind)?;
        let host = redirect_host(spec.redirect_host, listening);
        Ok((loopback, format!("http://{host}:{}/", listening.port())))
    }

    /// Points the endpoints of `spec` at the fake server of a test.
    #[cfg(test)]
    fn redirect_to_fake(&self, mut spec: Spec) -> Spec {
        if let Some(server) = &self.fake {
            spec.token_url = format!("{server}/token");
            if let Some(revocation) = &mut spec.revocation {
                revocation.url = format!("{server}/revoke");
            }
            if let Some(url) = spec.identity.url_mut() {
                *url = format!("{server}/identity");
            }
        }
        spec
    }

    /// The device authorization endpoint to use, given the provider's own.
    #[cfg(test)]
    fn device_url(&self, provider_url: String) -> String {
        self.device_url.clone().unwrap_or(provider_url)
    }

    #[cfg(not(test))]
    fn device_url(&self, provider_url: String) -> String {
        provider_url
    }

    /// Where a registration is posted: `url`, or in a test `/register` on the
    /// fake server.
    #[cfg(test)]
    fn registration_url(&self, url: String) -> String {
        match &self.fake {
            Some(server) => format!("{server}/register"),
            None => url,
        }
    }

    #[cfg(not(test))]
    fn registration_url(&self, url: String) -> String {
        url
    }

    /// Where a metadata document is fetched: `url`, or in a test the same
    /// path on the fake server.
    #[cfg(test)]
    fn metadata_url(&self, url: String) -> String {
        match (&self.fake, url.split_once("://")) {
            (Some(server), Some((_, rest))) => {
                format!(
                    "{server}/{}",
                    rest.split_once('/').map_or("", |(_, path)| path)
                )
            }
            _ => url,
        }
    }

    #[cfg(not(test))]
    fn metadata_url(&self, url: String) -> String {
        url
    }
}

/// The registration a custom provider carries. It is the person's own, so
/// nothing is assumed of it: a missing client id is a provider that was
/// discovered but never registered with.
fn custom_client(
    provider: &OAuthProvider,
    custom: &CustomOAuth,
) -> Result<ClientConfig, AuthError> {
    if custom.client_id.is_empty() {
        return Err(AuthError::new(
            AuthErrorKind::NotConfigured,
            format!(
                "{} has no client id: register the app at the server and enter it",
                provider::name(provider)
            ),
        ));
    }
    Ok(ClientConfig {
        client_id: custom.client_id.clone(),
        client_secret: custom
            .client_secret
            .clone()
            .filter(|secret| !secret.is_empty()),
        redirect: Redirect::Loopback,
    })
}

impl Authorizer for OAuthAuthorizer {
    fn begin(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        let client = self.client(provider)?.into_owned();
        let spec = self.spec(provider, purpose)?;
        let pkce = Pkce::generate()?;
        let state = random_state()?;
        let device = if spec.device_tokens {
            Some(random_state()?)
        } else {
            None
        };
        let hint = login_hint.map(str::trim).filter(|hint| !hint.is_empty());
        let (loopback, redirect_uri) = self.catch_redirect(provider, &client, &spec, &state)?;
        let url = {
            let mut params = vec![
                ("response_type", "code"),
                ("client_id", client.client_id.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("state", state.as_str()),
                ("code_challenge", pkce.challenge.as_str()),
                ("code_challenge_method", "S256"),
            ];
            let scope = spec.sign_in_scope();
            if !scope.is_empty() {
                params.push(("scope", scope.as_ref()));
            }
            params.extend(spec.authorize_params.iter().copied());
            if let Some(device) = &device {
                params.push(("device_id", device.as_str()));
                params.push(("device_name", provider::DEVICE_NAME));
            }
            if let Some(hint) = hint {
                params.push(("login_hint", hint));
            }
            redirect::with_query(&spec.authorize_url, &params)
        };
        Ok(Box::new(Pending {
            name: provider::name(provider),
            url,
            redirect_uri,
            state,
            verifier: pkce.verifier,
            client,
            spec,
            device,
            hint: hint.map(str::to_owned),
            http: self.http.clone(),
            clock: Arc::clone(&self.clock),
            loopback,
            finished: false,
        }))
    }

    fn refresh(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        let client = self.client(provider)?;
        let spec = self.spec(provider, purpose)?;
        let name = provider::name(provider);
        let assertion = spec
            .assertion(&client.client_id, self.clock.as_ref())
            .map_err(|error| from_provider(&name, error))?;
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        let basic = add_client(&mut form, &client, spec.client_auth, assertion.as_deref());
        if spec.token_scope {
            form.push(("scope", spec.scope.as_ref()));
        }
        if let Some(redirect_uri) = spec.refresh_redirect {
            form.push(("redirect_uri", redirect_uri));
        }
        let reply = self
            .http
            .token(&spec.token_url, &form, basic.as_deref())
            .map_err(|error| from_provider(&name, error))?;
        check_scope(&spec, &reply).map_err(|error| from_provider(&name, error))?;
        // Providers that do not rotate omit the refresh token, or repeat it.
        let rotated = reply
            .refresh_token
            .filter(|issued| issued.as_str() != refresh_token);
        Ok(Refreshed {
            token: token_of(self.clock.as_ref(), reply.access_token, reply.lifetime),
            refresh_token: rotated,
        })
    }

    fn begin_device(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
    ) -> Result<Box<dyn PendingDevice>, AuthError> {
        let name = provider::name(provider);
        let Some(device_url) = provider::device_url(provider, self.tenant()) else {
            return Err(AuthError::new(
                AuthErrorKind::Unsupported,
                format!("{name} offers no device code sign-in for mail"),
            ));
        };
        // A custom provider's endpoint is the person's to name: the client
        // secret goes to it.
        if !is_https_endpoint(&device_url) {
            return Err(AuthError::new(
                AuthErrorKind::NotConfigured,
                format!("the device authorization endpoint of {name} is not an https address"),
            ));
        }
        let client = self.client(provider)?;
        let spec = self.spec(provider, purpose)?;
        let assertion = spec
            .assertion(&client.client_id, self.clock.as_ref())
            .map_err(|error| from_provider(&name, error))?;
        let mut form = Vec::with_capacity(3);
        let scope = spec.sign_in_scope();
        if !scope.is_empty() {
            form.push(("scope", scope.as_ref()));
        }
        let basic = add_client(&mut form, &client, spec.client_auth, assertion.as_deref());
        let issued = self
            .http
            .device_authorization(&self.device_url(device_url), &form, basic.as_deref())
            .map_err(|error| from_provider(&name, error))?;
        Ok(Box::new(Device::new(
            name,
            issued,
            spec.token_url,
            (client.into_owned(), spec.client_auth, spec.client_key),
            spec.identity,
            self.http.clone(),
            Arc::clone(&self.clock),
        )))
    }

    fn revoke(&self, provider: &OAuthProvider, refresh_token: &str) -> Result<(), AuthError> {
        let spec = self.spec(provider, TokenPurpose::Mail)?;
        let Some(revocation) = &spec.revocation else {
            return Ok(());
        };
        let client = self.client(provider)?;
        // Yandex takes the access token, and revokes the refresh token issued
        // with it. Only the refresh token is kept, so trade it for one.
        let access_token;
        let token = if revocation.request == Request::AccessToken {
            access_token = self
                .refresh(provider, TokenPurpose::Mail, refresh_token)?
                .token
                .access_token;
            access_token.as_str()
        } else {
            refresh_token
        };
        let assertion = if revocation.names_client() {
            spec.assertion(&client.client_id, self.clock.as_ref())
                .map_err(|error| from_provider(&provider::name(provider), error))?
        } else {
            None
        };
        let (form, basic) = revocation.form(token, &client, spec.client_auth, assertion.as_deref());
        self.http
            .revoke(&revocation.url, &form, basic.as_deref())
            .map_err(|error| from_provider(&provider::name(provider), error))
    }

    fn register_client(&self, provider: &CustomOAuth) -> Result<ClientRegistration, AuthError> {
        let name = provider::custom_name(provider);
        let url = provider
            .registration_endpoint
            .as_deref()
            .filter(|url| !url.is_empty())
            .ok_or_else(|| {
                AuthError::new(
                    AuthErrorKind::NotConfigured,
                    format!("{name} has no registration endpoint: register the app at the server and enter its client id"),
                )
            })?;
        // The request carries the initial access token.
        if !is_https_endpoint(url) {
            return Err(AuthError::new(
                AuthErrorKind::NotConfigured,
                format!("the registration endpoint of {name} is not an https address"),
            ));
        }
        let request = register::Request::new(provider)?;
        let registered = self
            .http
            .register(
                &self.registration_url(url.to_owned()),
                &request.body,
                provider.initial_access_token.as_deref(),
            )
            .map_err(|error| from_provider(name, error))?;
        request
            .accept(registered)
            .map_err(|error| from_provider(name, error))
    }

    fn discover(&self, issuer: &str) -> Result<CustomOAuth, AuthError> {
        let located = metadata_urls(issuer)?;
        let mut failure = None;
        for url in located.urls {
            match self.http.document(&self.metadata_url(url)) {
                Ok(Some(body)) => match parse_metadata(&located.issuer, &body) {
                    Ok(found) => return Ok(found),
                    Err(error) => failure = Some(error),
                },
                Ok(None) => {}
                Err(error) => failure = Some(error),
            }
        }
        Err(failure.unwrap_or_else(|| {
            AuthError::new(
                AuthErrorKind::Unreachable,
                format!("{} publishes no OAuth server metadata", located.issuer),
            )
        }))
    }
}

/// A sign-in under way: what catches the redirect is ready (a listener, or
/// the host app) and the person has the address to open.
struct Pending {
    /// The provider's name for messages.
    name: Cow<'static, str>,
    url: String,
    /// The redirect address of the authorization request, repeated verbatim
    /// in the token request.
    redirect_uri: String,
    state: String,
    /// The PKCE code verifier.
    verifier: String,
    client: ClientConfig,
    spec: Spec,
    http: Http,
    clock: Arc<dyn Clock>,
    loopback: Loopback,
    /// The device id sent with the sign-in, for providers that tie a token
    /// to a device.
    device: Option<String>,
    /// The address the person said they sign in with.
    hint: Option<String>,
    /// The redirect was received: there is no more to wait for.
    finished: bool,
}

impl Pending {
    /// Fails when the sign-in was cancelled or is over.
    fn ensure_open(&self) -> Result<(), AuthError> {
        if self.loopback.cancelled() {
            return Err(cancelled());
        }
        if self.finished {
            return Err(invalid("this sign-in is already over"));
        }
        Ok(())
    }

    fn finish(&mut self) {
        self.finished = true;
        self.loopback.close();
    }

    /// Trades the authorization code for the first tokens.
    fn exchange(&self, code: &str) -> Result<Grant, AuthError> {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("code_verifier", self.verifier.as_str()),
        ];
        let assertion = self
            .spec
            .assertion(&self.client.client_id, self.clock.as_ref())
            .map_err(|error| from_provider(&self.name, error))?;
        let basic = add_client(
            &mut form,
            &self.client,
            self.spec.client_auth,
            assertion.as_deref(),
        );
        if self.spec.token_scope {
            form.push(("scope", self.spec.scope.as_ref()));
        }
        if let Some(device) = &self.device {
            form.push(("device_id", device.as_str()));
            form.push(("device_name", provider::DEVICE_NAME));
        }
        let name = self.name.as_ref();
        let reply = self
            .http
            .token(&self.spec.token_url, &form, basic.as_deref())
            .map_err(|error| from_provider(name, error))?;
        check_scope(&self.spec, &reply).map_err(|error| from_provider(name, error))?;
        let email = match reply.id_token.as_deref().and_then(id_token::email) {
            Some(email) => Some(email),
            None => identity::lookup(
                &self.http,
                &self.spec.identity,
                &reply.access_token,
                self.hint.as_deref(),
            )
            .map_err(|error| from_provider(name, error))?,
        };
        grant(self.clock.as_ref(), reply, email).map_err(|error| from_provider(name, error))
    }
}

impl PendingGrant for Pending {
    fn url(&self) -> &str {
        &self.url
    }

    fn wait(&mut self, timeout: Duration) -> Result<Grant, AuthError> {
        self.ensure_open()?;
        match self.loopback.wait(timeout) {
            Arrival::Cancelled => Err(cancelled()),
            Arrival::TimedOut => Err(AuthError::new(
                AuthErrorKind::TimedOut,
                "timed out waiting for the browser to return to the app",
            )),
            Arrival::Answer(answer) => {
                // The listener took its one request; nothing else will come.
                self.finished = true;
                self.exchange(&answer?)
            }
        }
    }

    fn complete(&mut self, redirect_url: &str) -> Result<Grant, AuthError> {
        self.ensure_open()?;
        let query = redirect::query_of(redirect_url.trim())
            .ok_or_else(|| invalid("the redirect address carries no query"))?;
        let code = match redirect::authorization_code(query, &self.state) {
            Ok(code) => code,
            Err(error) => {
                // A mangled address may be pasted again; the provider's
                // refusal is final.
                if error.kind != AuthErrorKind::Invalid {
                    self.finish();
                }
                return Err(error);
            }
        };
        self.finish();
        self.exchange(&code)
    }

    fn interrupter(&self) -> Arc<dyn Interrupt> {
        self.loopback.interrupter()
    }
}

fn cancelled() -> AuthError {
    AuthError::new(AuthErrorKind::Denied, "the sign-in was cancelled")
}

/// The host of the loopback redirect address. A provider that has the IPv4
/// loopback literal on record is given the IPv6 one when the listener ended
/// up on IPv6 (Google accepts both, RFC 8252 section 7.3); a name such as
/// `localhost` stays as the provider has it, and the browser resolves it to
/// whichever interface listens.
fn redirect_host(registered: &'static str, listening: SocketAddr) -> &'static str {
    if listening.is_ipv6() && registered.parse::<Ipv4Addr>().is_ok() {
        "[::1]"
    } else {
        registered
    }
}

/// The redirect address a registration declares, checked: a private-use
/// scheme (RFC 8252 section 7.1) or `https` (section 7.2). Plain `http` is
/// for the loopback listener alone, which a registration asks for with a
/// port.
fn registered_uri<'a>(provider: &OAuthProvider, uri: &'a str) -> Result<&'a str, AuthError> {
    let uri = uri.trim();
    let scheme = uri.split_once(':').map(|(scheme, _)| scheme);
    let named = scheme.is_some_and(|scheme| {
        let mut chars = scheme.chars();
        chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            && !scheme.eq_ignore_ascii_case("http")
    });
    if named && !uri.contains('#') && !uri.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Ok(uri)
    } else {
        Err(AuthError::new(
            AuthErrorKind::NotConfigured,
            format!(
                "the redirect address registered for {} is not a private-use scheme or https address",
                provider::name(provider)
            ),
        ))
    }
}

/// Adds the client's identity to a request to the token, device
/// authorization or revocation endpoint (RFC 6749 section 2.3.1): in the
/// request body, which every built-in provider accepts. A client with a
/// secret that proves itself with HTTP Basic (`auth`) is named in the
/// returned `Authorization` header value instead; a client without a secret
/// names itself in the body whichever `auth` says. A client that signs in
/// with a private key sends `assertion` (see [`Spec::assertion`]) and no
/// secret.
pub(crate) fn add_client<'a>(
    form: &mut Vec<(&'a str, &'a str)>,
    client: &'a ClientConfig,
    auth: OAuthClientAuth,
    assertion: Option<&'a str>,
) -> Option<String> {
    if let Some(assertion) = assertion {
        form.push(("client_id", client.client_id.as_str()));
        form.push(("client_assertion_type", ASSERTION_TYPE));
        form.push(("client_assertion", assertion));
        return None;
    }
    match (&client.client_secret, auth) {
        (Some(secret), OAuthClientAuth::Basic) => {
            // Both parts are form-encoded before they are joined (section 2.3.1).
            let credentials = format!(
                "{}:{}",
                redirect::encode(&client.client_id),
                redirect::encode(secret)
            );
            Some(format!("Basic {}", STANDARD.encode(credentials)))
        }
        _ => {
            form.push(("client_id", client.client_id.as_str()));
            if let Some(secret) = &client.client_secret {
                form.push(("client_secret", secret.as_str()));
            }
            None
        }
    }
}

/// Fails when the provider lists the scopes of a grant and one the app needs
/// is not among them: the grant predates the scope, or the person trimmed
/// it. Only a new sign-in can add it, so the account has to sign in again.
fn check_scope(spec: &Spec, reply: &Reply) -> Result<(), AuthError> {
    let Some(missing) = reply
        .scope
        .as_deref()
        .and_then(|granted| spec.missing_scope(granted))
    else {
        return Ok(());
    };
    Err(AuthError::new(
        AuthErrorKind::Denied,
        format!("the grant lacks the permission {missing}: sign in again and allow it"),
    ))
}

/// An access token that lives `lifetime` seconds from now.
fn token_of(clock: &dyn Clock, access_token: String, lifetime: i64) -> Token {
    Token {
        access_token,
        expires_at: clock.now().saturating_add(lifetime),
    }
}

/// What the first token request yields. A grant without a refresh token
/// cannot keep the account signed in: the provider withheld offline access.
pub(crate) fn grant(
    clock: &dyn Clock,
    reply: Reply,
    email: Option<String>,
) -> Result<Grant, AuthError> {
    let refresh_token = reply.refresh_token.ok_or_else(|| {
        invalid("the provider issued no refresh token (offline access was not granted)")
    })?;
    Ok(Grant {
        refresh_token,
        token: token_of(clock, reply.access_token, reply.lifetime),
        email,
    })
}
