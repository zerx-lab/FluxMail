//! Dynamic client registration (RFC 7591): the metadata FluxMail registers
//! itself with, and what is made of the server's answer.

use fluxmail_engine::{AuthError, AuthErrorKind, ClientRegistration};
use fluxmail_proto::{CustomOAuth, OAuthClientAuth};
use serde::Serialize;

use crate::error::invalid;
use crate::http::Registered;
use crate::provider::DEVICE_NAME;

/// The redirect addresses of the loopback listener, for either interface,
/// without a port: a server matches a loopback redirect whatever its port
/// (RFC 8252 section 7.3).
const REDIRECT_URIS: [&str; 2] = ["http://127.0.0.1/", "http://[::1]/"];

/// How a registered client proves itself at the token endpoint (RFC 7591
/// section 2, `token_endpoint_auth_method`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    /// A public client: no secret. An installed app cannot keep one, and
    /// PKCE protects the code exchange.
    None,
    Basic,
    Post,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Basic => "client_secret_basic",
            Self::Post => "client_secret_post",
        }
    }

    fn named(name: &str) -> Option<Self> {
        [Self::None, Self::Basic, Self::Post]
            .into_iter()
            .find(|method| method.name() == name)
    }

    /// The method to ask for among the server's `supported` ones: no secret
    /// when the server allows a public client, else the secret the way the
    /// server prefers. A server that names none takes HTTP Basic (RFC 8414
    /// section 2).
    fn choose(supported: &[String]) -> Result<Self, AuthError> {
        if supported.is_empty() {
            return Ok(Self::Basic);
        }
        [Self::None, Self::Basic, Self::Post]
            .into_iter()
            .find(|method| supported.iter().any(|name| name == method.name()))
            .ok_or_else(|| {
                AuthError::new(
                    AuthErrorKind::Unsupported,
                    "the server registers no client that FluxMail can authenticate as",
                )
            })
    }
}

/// The client metadata of a registration request (RFC 7591 section 2).
#[derive(Serialize)]
struct Metadata<'a> {
    client_name: &'static str,
    redirect_uris: [&'static str; 2],
    grant_types: [&'static str; 2],
    response_types: [&'static str; 1],
    token_endpoint_auth_method: &'static str,
    /// OpenID Connect registration: a native app may use loopback `http`
    /// redirects.
    application_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'a str>,
}

/// A registration request: the body to post, and the method it asks for.
pub(crate) struct Request {
    pub(crate) body: Vec<u8>,
    method: Method,
}

impl Request {
    /// What to post to register as a client of the server `provider`
    /// describes.
    pub(crate) fn new(provider: &CustomOAuth) -> Result<Self, AuthError> {
        let method = Method::choose(&provider.auth_methods_supported)?;
        let scope = provider.scopes.join(" ");
        let body = serde_json::to_vec(&Metadata {
            client_name: DEVICE_NAME,
            redirect_uris: REDIRECT_URIS,
            grant_types: ["authorization_code", "refresh_token"],
            response_types: ["code"],
            token_endpoint_auth_method: method.name(),
            application_type: "native",
            scope: Some(scope.as_str()).filter(|scope| !scope.is_empty()),
        })
        .map_err(|error| invalid(format!("cannot build the registration request: {error}")))?;
        Ok(Self { body, method })
    }

    /// The client the server registered. The server may register another
    /// method than the one asked for; it decides how the client signs in
    /// from then on.
    pub(crate) fn accept(&self, registered: Registered) -> Result<ClientRegistration, AuthError> {
        let method = match registered.auth_method.as_deref() {
            None => self.method,
            Some(name) => Method::named(name).ok_or_else(|| {
                invalid(format!(
                    "the server registered the client for {name}, which FluxMail cannot do"
                ))
            })?,
        };
        // A public client has no use for a secret the server sent anyway.
        let secret = match method {
            Method::None => None,
            Method::Basic | Method::Post => registered.client_secret,
        };
        Ok(ClientRegistration {
            client_id: registered.client_id,
            client_auth: match (method, secret.is_some()) {
                (Method::Basic, true) => OAuthClientAuth::Basic,
                _ => OAuthClientAuth::Post,
            },
            client_secret: secret,
            // `0` means the secret never expires (RFC 7591 section 3.2.1).
            secret_expires_at: registered.secret_expires_at.filter(|at| *at > 0),
        })
    }
}
