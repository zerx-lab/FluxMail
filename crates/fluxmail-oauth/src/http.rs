//! The endpoints the providers answer over HTTPS: the token endpoint (one
//! form POST, one JSON answer, RFC 6749 section 3.2), the revocation endpoint
//! (RFC 7009) and the lookup of the signed-in account's address.

use std::time::Duration;

use fluxmail_engine::{AuthError, AuthErrorKind};
use fluxmail_net::Network;
use serde::Deserialize;
use ureq::Agent;
use ureq::http::StatusCode;

use crate::error::{from_code, invalid};

/// Bounds a whole token request, connecting and reading included.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Bounds a revocation. It runs while an account is being removed, so it must
/// not hold the removal up for long.
const REVOKE_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// The space-separated scopes the access token carries, when the answer
    /// says (providers add it when the grant is not what was asked for, and
    /// Google and Fastmail always do).
    pub(crate) scope: Option<String>,
}

/// What the registration endpoint returns (RFC 7591 section 3.2.1).
pub(crate) struct Registered {
    pub(crate) client_id: String,
    pub(crate) client_secret: Option<String>,
    /// The `token_endpoint_auth_method` the client was registered with, when
    /// the answer says.
    pub(crate) auth_method: Option<String>,
    /// Unix seconds when the secret expires; `0` (the RFC's spelling of
    /// "never") is kept as it came.
    pub(crate) secret_expires_at: Option<i64>,
}

/// What the device authorization endpoint returns (RFC 8628 section 3.2).
pub(crate) struct DeviceReply {
    /// What the polls present; never shown to the person.
    pub(crate) device_code: String,
    pub(crate) user_code: String,
    pub(crate) verification_uri: String,
    /// Seconds the codes live from now.
    pub(crate) lifetime: i64,
    /// Seconds to wait between polls, when the provider says.
    pub(crate) interval: Option<i64>,
}

/// What one poll of the token endpoint with a device code found.
pub(crate) enum Polled {
    /// The person approved.
    Tokens(Reply),
    /// `authorization_pending`: not yet.
    Pending,
    /// `slow_down`: not yet, and poll less often from now on.
    SlowDown,
}

/// HTTPS to the providers' token endpoints; its connections run through the
/// shared [`Network`]: the proxy, the trusted certificate authorities and the
/// pins.
#[derive(Clone)]
pub(crate) struct Http {
    agent: Agent,
}

impl Http {
    /// With `https_only`, any other scheme is refused: the request carries
    /// the client secret, the authorization code and the refresh token. A
    /// plain-http client is for loopback test servers.
    pub(crate) fn new(network: &Network, https_only: bool) -> Self {
        let config = Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .https_only(https_only)
            // A token endpoint answers directly; a redirect would send the
            // secrets somewhere the provider's registry never named.
            .max_redirects(0)
            .http_status_as_error(false);
        Self {
            agent: fluxmail_net::http::agent(network, None, config),
        }
    }

    /// Posts `form` to `url` and reads the tokens out of the answer. `basic`
    /// is the whole `Authorization` header value of a client that proves
    /// itself with HTTP Basic.
    pub(crate) fn token(
        &self,
        url: &str,
        form: &[(&str, &str)],
        basic: Option<&str>,
    ) -> Result<Reply, AuthError> {
        let (status, body) = self.post(url, form, basic)?;
        if status.is_success() {
            reply(&body)
        } else {
            Err(refusal("the token endpoint", status, &body))
        }
    }

    /// Posts `form` to the device authorization endpoint `url` and reads the
    /// codes out of the answer.
    pub(crate) fn device_authorization(
        &self,
        url: &str,
        form: &[(&str, &str)],
        basic: Option<&str>,
    ) -> Result<DeviceReply, AuthError> {
        let (status, body) = self.post(url, form, basic)?;
        if status.is_success() {
            device_reply(&body)
        } else {
            Err(refusal("the device authorization endpoint", status, &body))
        }
    }

    /// Posts `form`, a device code for tokens, to `url`. The answers that
    /// mean "keep polling" are not errors.
    pub(crate) fn poll_device(
        &self,
        url: &str,
        form: &[(&str, &str)],
        basic: Option<&str>,
    ) -> Result<Polled, AuthError> {
        let (status, body) = self.post(url, form, basic)?;
        if status.is_success() {
            return reply(&body).map(Polled::Tokens);
        }
        match parse(&body).ok().and_then(|answer| answer.error).as_deref() {
            Some("authorization_pending") => Ok(Polled::Pending),
            Some("slow_down") => Ok(Polled::SlowDown),
            _ => Err(refusal("the token endpoint", status, &body)),
        }
    }

    /// Posts the JSON `body`, a client's metadata, to the registration
    /// endpoint `url` (RFC 7591 section 3.1), presenting `token` as the
    /// initial access token when there is one.
    pub(crate) fn register(
        &self,
        url: &str,
        body: &[u8],
        token: Option<&str>,
    ) -> Result<Registered, AuthError> {
        let mut request = self
            .agent
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json");
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let response = request.send(body).map_err(transport)?;
        let (status, body) = read(response)?;
        if status.is_success() {
            registered(&body)
        } else {
            // A refusal of the metadata or the token is the person's input
            // to correct, whatever code the server gives it.
            let mut error = refusal("the registration endpoint", status, &body);
            if error.kind != AuthErrorKind::Unreachable {
                error.kind = AuthErrorKind::Invalid;
            }
            Err(error)
        }
    }

    fn post(
        &self,
        url: &str,
        form: &[(&str, &str)],
        basic: Option<&str>,
    ) -> Result<(StatusCode, Vec<u8>), AuthError> {
        let mut request = self.agent.post(url);
        if let Some(basic) = basic {
            request = request.header("Authorization", basic);
        }
        let response = request.send_form(form.iter().copied()).map_err(transport)?;
        read(response)
    }

    /// Asks FluxMail's own service at `url`, as the device `session` belongs
    /// to if there is one: posts `body`, or gets without one.
    pub(crate) fn json(
        &self,
        url: &str,
        session: Option<&str>,
        body: Option<&serde_json::Value>,
    ) -> Result<(StatusCode, Vec<u8>), AuthError> {
        let session = session.map(|session| format!("Bearer {session}"));
        let response = match body {
            Some(body) => {
                let mut request = self
                    .agent
                    .post(url)
                    .header("Content-Type", "application/json");
                if let Some(session) = session {
                    request = request.header("Authorization", session);
                }
                request.send(body.to_string())
            }
            None => {
                let mut request = self.agent.get(url);
                if let Some(session) = session {
                    request = request.header("Authorization", session);
                }
                request.call()
            }
        };
        read(response.map_err(transport)?)
    }

    /// Posts `form` to the revocation endpoint at `url` (RFC 7009). A token
    /// the provider calls invalid is as good as revoked: the grant is gone
    /// either way.
    pub(crate) fn revoke(
        &self,
        url: &str,
        form: &[(&str, &str)],
        basic: Option<&str>,
    ) -> Result<(), AuthError> {
        let mut request = self.agent.post(url);
        if let Some(basic) = basic {
            request = request.header("Authorization", basic);
        }
        let response = request
            .config()
            .timeout_global(Some(REVOKE_TIMEOUT))
            .build()
            .send_form(form.iter().copied())
            .map_err(transport)?;
        let (status, body) = read(response)?;
        if status.is_success() {
            return Ok(());
        }
        match parse(&body) {
            Ok(Answer {
                error: Some(code), ..
            }) if matches!(code.as_str(), "invalid_token" | "invalid_grant") => Ok(()),
            _ => Err(refusal("the revocation endpoint", status, &body)),
        }
    }

    /// Gets the JSON document at `url` (an authorization server's metadata),
    /// or `None` when there is none there: no document, or the server does not
    /// serve that path. Nothing is presented with the request.
    pub(crate) fn document(&self, url: &str) -> Result<Option<Vec<u8>>, AuthError> {
        let response = self
            .agent
            .get(url)
            .header("Accept", "application/json")
            .call()
            .map_err(transport)?;
        let (status, body) = read(response)?;
        if status.is_success() {
            Ok(Some(body))
        } else if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
            Ok(None)
        } else {
            Err(AuthError::new(
                if transient(status) {
                    AuthErrorKind::Unreachable
                } else {
                    AuthErrorKind::Invalid
                },
                format!("the metadata document answered {status}"),
            ))
        }
    }

    /// Gets the document at `url`, presenting `authorization` (the whole
    /// header value), and returns its body.
    pub(crate) fn get(&self, url: &str, authorization: &str) -> Result<Vec<u8>, AuthError> {
        let response = self
            .agent
            .get(url)
            .header("Authorization", authorization)
            .call()
            .map_err(transport)?;
        let (status, body) = read(response)?;
        if status.is_success() {
            Ok(body)
        } else {
            Err(AuthError::new(
                if transient(status) {
                    AuthErrorKind::Unreachable
                } else {
                    AuthErrorKind::Invalid
                },
                format!("the account lookup answered {status}"),
            ))
        }
    }
}

/// The status and the body of an answer, the body bounded.
fn read(
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<(StatusCode, Vec<u8>), AuthError> {
    let status = response.status();
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_BODY)
        .read_to_vec()
        .map_err(transport)?;
    Ok((status, body))
}

/// Whether a failure status may pass: a server error, or a request the
/// server asks to be repeated later.
fn transient(status: StatusCode) -> bool {
    status.is_server_error()
        || status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
}

/// The JSON object of a token answer, success and error alike.
#[derive(Deserialize)]
struct Answer {
    access_token: Option<String>,
    expires_in: Option<Seconds>,
    refresh_token: Option<String>,
    id_token: Option<String>,
    scope: Option<String>,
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

/// The JSON object of a device authorization answer.
#[derive(Deserialize)]
struct DeviceAnswer {
    device_code: Option<String>,
    user_code: Option<String>,
    verification_uri: Option<String>,
    expires_in: Option<Seconds>,
    interval: Option<Seconds>,
    error: Option<String>,
    error_description: Option<String>,
}

fn device_reply(body: &[u8]) -> Result<DeviceReply, AuthError> {
    let answer: DeviceAnswer = serde_json::from_slice(body).map_err(|error| {
        invalid(format!(
            "the device authorization endpoint did not answer JSON: {error}"
        ))
    })?;
    if let Some(code) = &answer.error {
        return Err(from_code(code, answer.error_description.as_deref()));
    }
    let field = |value: Option<String>, name: &str| {
        value
            .filter(|text| !text.is_empty())
            .ok_or_else(|| invalid(format!("the device authorization answer has no {name}")))
    };
    let verification_uri = field(answer.verification_uri, "verification address")?;
    // The person is told to open it: it must not be a plain-http address.
    if !verification_uri.starts_with("https://") {
        return Err(invalid(
            "the device authorization answer's verification address is not https",
        ));
    }
    let lifetime = answer
        .expires_in
        .and_then(|seconds| seconds.get())
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| invalid("the device authorization answer has no lifetime"))?;
    Ok(DeviceReply {
        device_code: field(answer.device_code, "device code")?,
        user_code: field(answer.user_code, "user code")?,
        verification_uri,
        lifetime,
        interval: answer.interval.and_then(|seconds| seconds.get()),
    })
}

/// The JSON object of a registration answer.
#[derive(Deserialize)]
struct RegisteredAnswer {
    client_id: Option<String>,
    client_secret: Option<String>,
    client_secret_expires_at: Option<Seconds>,
    token_endpoint_auth_method: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

fn registered(body: &[u8]) -> Result<Registered, AuthError> {
    let answer: RegisteredAnswer = serde_json::from_slice(body).map_err(|error| {
        invalid(format!(
            "the registration endpoint did not answer JSON: {error}"
        ))
    })?;
    if let Some(code) = &answer.error {
        return Err(from_code(code, answer.error_description.as_deref()));
    }
    Ok(Registered {
        client_id: answer
            .client_id
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid("the registration answer has no client id"))?,
        client_secret: answer.client_secret.filter(|secret| !secret.is_empty()),
        auth_method: answer
            .token_endpoint_auth_method
            .filter(|method| !method.is_empty()),
        secret_expires_at: answer
            .client_secret_expires_at
            .and_then(|seconds| seconds.get()),
    })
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
        scope: answer.scope.filter(|scope| !scope.trim().is_empty()),
    })
}

fn parse(body: &[u8]) -> Result<Answer, AuthError> {
    serde_json::from_slice(body)
        .map_err(|error| invalid(format!("the token endpoint did not answer JSON: {error}")))
}

/// The error for a request `endpoint` answered with a failure status.
fn refusal(endpoint: &str, status: StatusCode, body: &[u8]) -> AuthError {
    if status.is_server_error() {
        return AuthError::new(
            AuthErrorKind::Unreachable,
            format!("{endpoint} answered {status}"),
        );
    }
    match parse(body) {
        Ok(Answer {
            error: Some(code),
            error_description,
            ..
        }) => from_code(&code, error_description.as_deref()),
        _ if transient(status) => AuthError::new(
            AuthErrorKind::Unreachable,
            format!("{endpoint} answered {status}"),
        ),
        _ => invalid(format!("{endpoint} answered {status}")),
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
    AuthError::new(kind, format!("the request failed: {error}"))
}
