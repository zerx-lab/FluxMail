//! The HTTP side of a session: one `ureq` agent, the credential, and the
//! mapping of HTTP and transport failures to [`RemoteError`]s.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{Credential, Interrupt, Login, RemoteError, RemoteErrorKind};
use serde::Deserialize;
use ureq::config::RedirectAuthHeaders;
use ureq::http::{HeaderValue, Response};
use ureq::{Agent, Body};

use crate::api::protocol;

/// How long a name lookup may take.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a TCP and TLS connect may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the server may stay silent mid-request or mid-answer. Applies to
/// every socket read and write, so a stalled blob transfer ends too.
const IO_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest an API call may take as a whole.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Redirects followed per request (`/.well-known/jmap` to the session).
const MAX_REDIRECTS: u32 = 5;
/// The largest JSON answer read.
const MAX_JSON: u64 = 64 * 1024 * 1024;
/// The largest blob downloaded into memory.
const MAX_BLOB: u64 = 512 * 1024 * 1024;
/// The largest error body read for its explanation.
const MAX_PROBLEM: u64 = 64 * 1024;

/// One signed-in HTTP client.
#[derive(Clone)]
pub(crate) struct Http {
    agent: Agent,
    /// The `Authorization` header value.
    auth: HeaderValue,
    interrupted: Arc<AtomicBool>,
}

impl std::fmt::Debug for Http {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Http").finish_non_exhaustive()
    }
}

impl Http {
    /// A client that signs in with `login`. `https_only` refuses every
    /// plain-text URL, redirects included.
    pub(crate) fn new(login: &Login<'_>, https_only: bool) -> Result<Self, RemoteError> {
        let auth = match login.credential {
            Credential::Password(password) => {
                let pair = format!("{}:{password}", login.username);
                format!("Basic {}", STANDARD.encode(pair))
            }
            Credential::Bearer(token) => format!("Bearer {token}"),
        };
        let mut auth = HeaderValue::from_str(&auth).map_err(|_| {
            RemoteError::new(
                RemoteErrorKind::Rejected,
                "the credential cannot be sent in an HTTP header",
            )
        })?;
        auth.set_sensitive(true);
        let mut config = Agent::config_builder()
            .https_only(https_only)
            .http_status_as_error(false)
            .max_redirects(MAX_REDIRECTS)
            // The session resource is often reached through a redirect on
            // the same host; credentials never follow one to another host.
            .redirect_auth_headers(RedirectAuthHeaders::SameHost)
            .timeout_resolve(Some(RESOLVE_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_per_read(Some(IO_TIMEOUT))
            .timeout_per_write(Some(IO_TIMEOUT))
            .max_idle_connections(2)
            .max_idle_connections_per_host(2);
        if !https_only {
            // Plain HTTP is for loopback servers in tests: never via a proxy.
            config = config.proxy(None);
        }
        Ok(Self {
            agent: Agent::new_with_config(config.build()),
            auth,
            interrupted: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Whether [`Interrupt::interrupt`] ran.
    pub(crate) fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }

    /// A handle that ends every call of this client, from any thread.
    pub(crate) fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::new(Interrupter {
            agent: self.agent.clone(),
            flag: Arc::clone(&self.interrupted),
        })
    }

    /// Ends every call in flight and refuses new ones.
    pub(crate) fn shutdown(&self) {
        self.agent.clone().shutdown();
    }

    /// What a failed call reports: the interruption, when that is what
    /// ended it (the transport's own error then says little).
    fn settle(&self, error: RemoteError) -> RemoteError {
        if self.interrupted() {
            interrupted()
        } else {
            error
        }
    }

    /// `GET url` as JSON; the whole body.
    pub(crate) fn get_json(&self, url: &str) -> Result<Vec<u8>, RemoteError> {
        let request = self
            .agent
            .get(url)
            .header("Authorization", self.auth.clone())
            .header("Accept", "application/json")
            .config()
            .timeout_global(Some(CALL_TIMEOUT))
            .build();
        let mut response = checked(request.call()).map_err(|error| self.settle(error))?;
        read_body(response.body_mut(), MAX_JSON).map_err(|error| self.settle(error))
    }

    /// `POST body` to the API URL; the whole answer.
    pub(crate) fn post_json(&self, url: &str, body: &[u8]) -> Result<Vec<u8>, RemoteError> {
        let request = self
            .agent
            .post(url)
            .header("Authorization", self.auth.clone())
            .header("Accept", "application/json")
            .content_type("application/json")
            .config()
            .timeout_global(Some(CALL_TIMEOUT))
            .build();
        let mut response = checked(request.send(body)).map_err(|error| self.settle(error))?;
        read_body(response.body_mut(), MAX_JSON).map_err(|error| self.settle(error))
    }

    /// Uploads `data` as a blob; the server's JSON answer.
    pub(crate) fn upload(
        &self,
        url: &str,
        content_type: &str,
        data: &[u8],
    ) -> Result<Vec<u8>, RemoteError> {
        let request = self
            .agent
            .post(url)
            .header("Authorization", self.auth.clone())
            .header("Accept", "application/json")
            .content_type(content_type);
        let mut response = checked(request.send(data)).map_err(|error| self.settle(error))?;
        read_body(response.body_mut(), MAX_JSON).map_err(|error| self.settle(error))
    }

    /// Downloads a blob; `None` when it does not exist.
    pub(crate) fn download(&self, url: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        let request = self
            .agent
            .get(url)
            .header("Authorization", self.auth.clone());
        let response = match request.call() {
            Ok(response) => response,
            Err(error) => return Err(self.settle(transport_error(&error))),
        };
        let status = response.status().as_u16();
        if status == 404 || status == 410 {
            return Ok(None);
        }
        let mut response = checked(Ok(response)).map_err(|error| self.settle(error))?;
        read_body(response.body_mut(), MAX_BLOB)
            .map(Some)
            .map_err(|error| self.settle(error))
    }

    /// Opens a server-sent events stream. Every read waits at most
    /// `read_timeout`; there is no limit on the stream as a whole.
    pub(crate) fn open_stream(
        &self,
        url: &str,
        read_timeout: Duration,
    ) -> Result<Body, RemoteError> {
        let request = self
            .agent
            .get(url)
            .header("Authorization", self.auth.clone())
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-cache")
            .config()
            .timeout_per_read(Some(read_timeout))
            .build();
        let response = checked(request.call()).map_err(|error| self.settle(error))?;
        Ok(response.into_body())
    }
}

/// The error of a call that another thread ended.
pub(crate) fn interrupted() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, "the session was interrupted")
}

/// Ends a [`Http`] client's calls from another thread.
struct Interrupter {
    agent: Agent,
    flag: Arc<AtomicBool>,
}

impl Interrupt for Interrupter {
    fn interrupt(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.agent.clone().shutdown();
    }
}

/// A successful response, or the error its status stands for.
fn checked(response: Result<Response<Body>, ureq::Error>) -> Result<Response<Body>, RemoteError> {
    let mut response = response.map_err(|error| transport_error(&error))?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(response);
    }
    let detail = read_problem(response.body_mut());
    Err(status_error(status, detail))
}

/// The error for an unsuccessful HTTP status, with the server's own
/// explanation when it gave one.
pub(crate) fn status_error(status: u16, detail: Option<String>) -> RemoteError {
    let kind = match status {
        401 | 403 => RemoteErrorKind::Rejected,
        408 | 429 | 500..=599 => RemoteErrorKind::Unreachable,
        _ => RemoteErrorKind::Protocol,
    };
    let message = match detail {
        Some(detail) => format!("the server answered HTTP {status}: {detail}"),
        None => format!("the server answered HTTP {status}"),
    };
    RemoteError::new(kind, message)
}

#[derive(Deserialize)]
struct Problem {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

/// What an error body says: the fields of a problem document (RFC 7807,
/// RFC 8620 §3.6.1), else the text itself, shortened.
fn read_problem(body: &mut Body) -> Option<String> {
    let bytes = body.with_config().limit(MAX_PROBLEM).read_to_vec().ok()?;
    if let Ok(problem) = serde_json::from_slice::<Problem>(&bytes) {
        let parts: Vec<String> = [problem.kind, problem.title, problem.detail, problem.limit]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("; "));
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let text: String = text.trim().chars().take(200).collect();
    (!text.is_empty()).then_some(text)
}

/// The error for a request that failed before or while the server answered.
fn transport_error(error: &ureq::Error) -> RemoteError {
    match error {
        ureq::Error::RequireHttpsOnly(url) => protocol(format!(
            "the server sent a plain-text URL ({url}); only HTTPS is used"
        )),
        ureq::Error::BadUri(uri) => protocol(format!("the server sent a malformed URL: {uri}")),
        ureq::Error::Http(error) => protocol(format!("cannot build the HTTP request: {error}")),
        ureq::Error::Protocol(error) => protocol(format!("malformed HTTP response: {error}")),
        ureq::Error::BodyExceedsLimit(limit) => {
            protocol(format!("the response is larger than {limit} bytes"))
        }
        ureq::Error::TooManyRedirects | ureq::Error::RedirectFailed => {
            protocol("the server redirects in circles")
        }
        other => RemoteError::new(RemoteErrorKind::Unreachable, other.to_string()),
    }
}

/// The whole body, at most `limit` bytes.
fn read_body(body: &mut Body, limit: u64) -> Result<Vec<u8>, RemoteError> {
    let hint = body
        .content_length()
        .filter(|length| *length <= limit)
        .and_then(|length| usize::try_from(length).ok())
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(hint);
    body.with_config()
        .limit(limit)
        .reader()
        .read_to_end(&mut bytes)
        .map_err(|error| {
            RemoteError::new(
                RemoteErrorKind::Unreachable,
                format!("the response broke off: {error}"),
            )
        })?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_what_the_account_should_do() {
        assert_eq!(status_error(401, None).kind, RemoteErrorKind::Rejected);
        assert_eq!(status_error(403, None).kind, RemoteErrorKind::Rejected);
        assert_eq!(status_error(429, None).kind, RemoteErrorKind::Unreachable);
        assert_eq!(status_error(503, None).kind, RemoteErrorKind::Unreachable);
        assert_eq!(status_error(400, None).kind, RemoteErrorKind::Protocol);
        assert_eq!(status_error(413, None).kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn the_credential_never_shows_in_debug_output() {
        let login = Login {
            username: "ada@example.com",
            credential: Credential::Password("hunter2"),
        };
        let http = Http::new(&login, true).unwrap();
        assert!(!format!("{http:?}").contains("hunter2"));
        assert_eq!(
            http.auth.to_str().unwrap(),
            format!("Basic {}", STANDARD.encode("ada@example.com:hunter2"))
        );
    }

    #[test]
    fn a_bearer_token_is_sent_as_is() {
        let login = Login {
            username: "ada@example.com",
            credential: Credential::Bearer("ya29.token"),
        };
        let http = Http::new(&login, true).unwrap();
        assert_eq!(http.auth.to_str().unwrap(), "Bearer ya29.token");
    }

    #[test]
    fn a_credential_that_breaks_the_header_is_rejected_up_front() {
        let login = Login {
            username: "ada@example.com",
            credential: Credential::Bearer("line\nbreak"),
        };
        let error = Http::new(&login, true).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
    }
}
