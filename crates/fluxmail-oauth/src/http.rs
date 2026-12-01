//! The token endpoint: one form POST, one JSON answer (RFC 6749 section 3.2).

use std::time::Duration;

use fluxmail_engine::{AuthError, AuthErrorKind};
use serde::Deserialize;
use ureq::Agent;
use ureq::http::StatusCode;

use crate::error::{from_code, invalid};

/// Bounds a whole token request, connecting and reading included.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Token answers are a few KiB; an id token is the bulk.
const MAX_BODY: u64 = 256 * 1024;

/// Used when the answer omits `expires_in` (RFC 6749 makes it optional);
/// every provider supported here hands out one-hour tokens.
const DEFAULT_LIFETIME: i64 = 3600;

/// What a successful token request returns.
pub(crate) struct Reply {
    pub(crate) access_token: String,
    /// Seconds the access token lives from now.
    pub(crate) lifetime: i64,
    pub(crate) refresh_token: Option<String>,
    /// The OpenID Connect identity token, a JWT, when `openid` was asked for.
    pub(crate) id_token: Option<String>,
}

/// HTTPS to the providers' token endpoints, on rustls with the bundled web
/// PKI roots.
#[derive(Clone)]
pub(crate) struct Http {
    agent: Agent,
}

impl Http {
    /// With `https_only`, any other scheme is refused: the request carries
    /// the client secret, the authorization code and the refresh token. A
    /// plain-http client is for loopback test servers and never uses a proxy.
    pub(crate) fn new(https_only: bool) -> Self {
        let mut config = Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .https_only(https_only)
            // A token endpoint answers directly; a redirect would send the
            // secrets somewhere the provider's registry never named.
            .max_redirects(0)
            .http_status_as_error(false);
        if !https_only {
            config = config.proxy(None);
        }
        Self {
            agent: Agent::new_with_config(config.build()),
        }
    }

    /// Posts `form` to `url` and reads the tokens out of the answer.
    pub(crate) fn token(&self, url: &str, form: &[(&str, &str)]) -> Result<Reply, AuthError> {
        let mut response = self
            .agent
            .post(url)
            .send_form(form.iter().copied())
            .map_err(transport)?;
        let status = response.status();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_vec()
            .map_err(transport)?;
        if status.is_success() {
            reply(&body)
        } else {
            Err(refusal(status, &body))
        }
    }
}

/// The JSON object of a token answer, success and error alike.
#[derive(Deserialize)]
struct Answer {
    access_token: Option<String>,
    expires_in: Option<Seconds>,
    refresh_token: Option<String>,
    id_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// `expires_in` is a number, though some servers quote it.
#[derive(Deserialize)]
#[serde(untagged)]
enum Seconds {
    Number(i64),
    Text(String),
}

impl Seconds {
    fn get(&self) -> Option<i64> {
        match self {
            Self::Number(seconds) => Some(*seconds),
            Self::Text(text) => text.trim().parse().ok(),
        }
    }
}

fn reply(body: &[u8]) -> Result<Reply, AuthError> {
    let answer = parse(body)?;
    if let Some(code) = &answer.error {
        return Err(from_code(code, answer.error_description.as_deref()));
    }
    let access_token = answer
        .access_token
        .filter(|token| !token.is_empty())
        .ok_or_else(|| invalid("the token endpoint's answer has no access token"))?;
    Ok(Reply {
        access_token,
        lifetime: answer
            .expires_in
            .and_then(|seconds| seconds.get())
            .unwrap_or(DEFAULT_LIFETIME)
            .max(0),
        refresh_token: answer.refresh_token.filter(|token| !token.is_empty()),
        id_token: answer.id_token.filter(|token| !token.is_empty()),
    })
}

fn parse(body: &[u8]) -> Result<Answer, AuthError> {
    serde_json::from_slice(body)
        .map_err(|error| invalid(format!("the token endpoint did not answer JSON: {error}")))
}

/// The error for a token request the server answered with a failure status.
fn refusal(status: StatusCode, body: &[u8]) -> AuthError {
    if status.is_server_error() {
        return AuthError::new(
            AuthErrorKind::Unreachable,
            format!("the token endpoint answered {status}"),
        );
    }
    match parse(body) {
        Ok(Answer {
            error: Some(code),
            error_description,
            ..
        }) => from_code(&code, error_description.as_deref()),
        _ if status == StatusCode::REQUEST_TIMEOUT || status == StatusCode::TOO_MANY_REQUESTS => {
            AuthError::new(
                AuthErrorKind::Unreachable,
                format!("the token endpoint answered {status}"),
            )
        }
        _ => invalid(format!("the token endpoint answered {status}")),
    }
}

/// A request that failed before an answer: the network, or a request the
/// client itself refuses to make.
fn transport(error: ureq::Error) -> AuthError {
    let kind = match error {
        ureq::Error::BadUri(_)
        | ureq::Error::Http(_)
        | ureq::Error::RequireHttpsOnly(_)
        | ureq::Error::BodyExceedsLimit(_)
        | ureq::Error::Protocol(_)
        | ureq::Error::TooManyRedirects
        | ureq::Error::RedirectFailed => AuthErrorKind::Invalid,
        _ => AuthErrorKind::Unreachable,
    };
    AuthError::new(kind, format!("the token request failed: {error}"))
}
