//! [`OAuthAuthorizer`]: the authorization code flow with PKCE and a loopback
//! redirect (RFC 6749 section 4.1, RFC 7636, RFC 8252), and refresh tokens.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{
    AuthError, AuthErrorKind, Authorizer, Clock, Grant, Interrupt, PendingGrant, Refreshed, Token,
    TokenPurpose,
};
use fluxmail_proto::OAuthProvider;

use crate::error::{from_provider, invalid};
use crate::http::{Http, Reply};
use crate::loopback::{Arrival, Loopback};
use crate::pkce::{Pkce, random_state};
use crate::provider::{self, Spec};
use crate::{id_token, redirect};

/// The app's registration with one provider, made in the provider's
/// developer console.
#[derive(Clone, PartialEq, Eq)]
pub struct ClientConfig {
    pub client_id: String,
    /// Google's and Yahoo's console issue a secret even for installed apps
    /// (which cannot keep it secret) and want it with every token request.
    /// Microsoft's public clients have none.
    pub client_secret: Option<String>,
}

impl fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientConfig")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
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
}

/// An [`Authorizer`] speaking to Google, Microsoft and Yahoo over HTTPS.
pub struct OAuthAuthorizer {
    clients: OAuthClients,
    clock: Arc<dyn Clock>,
    http: Http,
    /// Where token requests go instead of the provider's endpoint.
    #[cfg(test)]
    token_url: Option<String>,
}

impl OAuthAuthorizer {
    /// An authorizer for `clients`. `clock` dates the access tokens: the
    /// expiry of a [`Token`] is `clock.now()` plus the lifetime the provider
    /// grants.
    pub fn new(clients: OAuthClients, clock: Arc<dyn Clock>) -> Self {
        Self {
            clients,
            clock,
            http: Http::new(true),
            #[cfg(test)]
            token_url: None,
        }
    }

    /// An authorizer whose token requests go to a plain-http `token_url`
    /// (a fake server on loopback) whichever provider they are for.
    #[cfg(test)]
    pub(crate) fn with_token_url(
        clients: OAuthClients,
        clock: Arc<dyn Clock>,
        token_url: String,
    ) -> Self {
        Self {
            clients,
            clock,
            http: Http::new(false),
            token_url: Some(token_url),
        }
    }

    fn client(&self, provider: OAuthProvider) -> Result<&ClientConfig, AuthError> {
        let client = match provider {
            OAuthProvider::Google => &self.clients.google,
            OAuthProvider::Microsoft => &self.clients.microsoft,
            OAuthProvider::Yahoo => &self.clients.yahoo,
        };
        client
            .as_ref()
            .filter(|client| !client.client_id.is_empty())
            .ok_or_else(|| {
                AuthError::new(
                    AuthErrorKind::NotConfigured,
                    format!("this app has no {} OAuth client", provider::name(provider)),
                )
            })
    }

    fn spec(&self, provider: OAuthProvider, purpose: TokenPurpose) -> Result<Spec, AuthError> {
        let tenant = self
            .clients
            .microsoft_tenant
            .as_deref()
            .map(str::trim)
            .filter(|tenant| !tenant.is_empty())
            .unwrap_or("common");
        let spec = provider::spec(provider, purpose, tenant)?;
        let token_url = self.token_url(spec.token_url);
        Ok(Spec { token_url, ..spec })
    }

    /// The token endpoint to use, given the provider's own.
    #[cfg(test)]
    fn token_url(&self, provider_url: String) -> String {
        self.token_url.clone().unwrap_or(provider_url)
    }

    #[cfg(not(test))]
    fn token_url(&self, provider_url: String) -> String {
        provider_url
    }
}

impl Authorizer for OAuthAuthorizer {
    fn begin(
        &self,
        provider: OAuthProvider,
        purpose: TokenPurpose,
        login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        let client = self.client(provider)?.clone();
        let spec = self.spec(provider, purpose)?;
        let pkce = Pkce::generate()?;
        let state = random_state()?;
        let loopback = Loopback::start(state.clone())?;
        let redirect_uri = format!("http://{}:{}/", spec.redirect_host, loopback.port());
        let url = {
            let mut params = vec![
                ("response_type", "code"),
                ("client_id", client.client_id.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("scope", spec.scope),
                ("state", state.as_str()),
                ("code_challenge", pkce.challenge.as_str()),
                ("code_challenge_method", "S256"),
            ];
            params.extend(spec.authorize_params.iter().copied());
            if let Some(hint) = login_hint.map(str::trim).filter(|hint| !hint.is_empty()) {
                params.push(("login_hint", hint));
            }
            redirect::with_query(&spec.authorize_url, &params)
        };
        Ok(Box::new(Pending {
            provider,
            url,
            redirect_uri,
            state,
            verifier: pkce.verifier,
            client,
            spec,
            http: self.http.clone(),
            clock: Arc::clone(&self.clock),
            loopback,
            finished: false,
        }))
    }

    fn refresh(
        &self,
        provider: OAuthProvider,
        purpose: TokenPurpose,
        refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        let client = self.client(provider)?;
        let spec = self.spec(provider, purpose)?;
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        add_client(&mut form, client);
        if spec.token_scope {
            form.push(("scope", spec.scope));
        }
        if let Some(redirect_uri) = spec.refresh_redirect {
            form.push(("redirect_uri", redirect_uri));
        }
        let reply = self
            .http
            .token(&spec.token_url, &form)
            .map_err(|error| from_provider(provider::name(provider), error))?;
        // Providers that do not rotate omit the refresh token, or repeat it.
        let rotated = reply
            .refresh_token
            .filter(|issued| issued.as_str() != refresh_token);
        Ok(Refreshed {
            token: token_of(self.clock.as_ref(), reply.access_token, reply.lifetime),
            refresh_token: rotated,
        })
    }
}

/// A sign-in under way: the loopback listener is up and the person has the
/// address to open.
struct Pending {
    provider: OAuthProvider,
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
        add_client(&mut form, &self.client);
        if self.spec.token_scope {
            form.push(("scope", self.spec.scope));
        }
        let name = provider::name(self.provider);
        let reply = self
            .http
            .token(&self.spec.token_url, &form)
            .map_err(|error| from_provider(name, error))?;
        grant(self.clock.as_ref(), reply).map_err(|error| from_provider(name, error))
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

/// Adds the client's identity to a token request (RFC 6749 section 2.3.1,
/// in the request body, which every provider here accepts).
fn add_client<'a>(form: &mut Vec<(&'a str, &'a str)>, client: &'a ClientConfig) {
    form.push(("client_id", client.client_id.as_str()));
    if let Some(secret) = &client.client_secret {
        form.push(("client_secret", secret.as_str()));
    }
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
fn grant(clock: &dyn Clock, reply: Reply) -> Result<Grant, AuthError> {
    let refresh_token = reply.refresh_token.ok_or_else(|| {
        invalid("the provider issued no refresh token (offline access was not granted)")
    })?;
    Ok(Grant {
        refresh_token,
        token: token_of(clock, reply.access_token, reply.lifetime),
        email: reply.id_token.as_deref().and_then(id_token::email),
    })
}
