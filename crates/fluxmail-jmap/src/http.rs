//! The HTTP side of a session: one `ureq` agent on the shared network, the
//! credential, and the mapping of HTTP and transport failures to
//! [`RemoteError`]s.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{
    Credential, Interrupt, Login, RemoteError, RemoteErrorKind, cut, parse_retry_after,
};
use fluxmail_net::{ClientIdentity, Link, Network};
use serde::Deserialize;
use ureq::config::RedirectAuthHeaders;
use ureq::http::{HeaderValue, Response};
use ureq::{Agent, Body, RequestBuilder, ResponseExt};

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
    network: Network,
    identity: Option<Arc<ClientIdentity>>,
    https_only: bool,
    /// Sockets of connections the agent does not own (the WebSocket push),
    /// ended with it.
    links: Arc<Mutex<Vec<Arc<Link>>>>,
    /// The `Authorization` header value; none when a TLS client certificate
    /// is what proves who signs in.
    auth: Option<HeaderValue>,
    interrupted: Arc<AtomicBool>,
}

impl std::fmt::Debug for Http {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Http").finish_non_exhaustive()
    }
}

impl Http {
    /// A client whose connections run through `network`, that signs in with
    /// `login`. `https_only` refuses every plain-text URL, redirects
    /// included.
    pub(crate) fn new(
        network: &Network,
        login: &Login<'_>,
        https_only: bool,
    ) -> Result<Self, RemoteError> {
        let (auth, identity) = match login.credential {
            Credential::Password(password) => {
                let pair = format!("{}:{password}", login.username);
                (Some(format!("Basic {}", STANDARD.encode(pair))), None)
            }
            Credential::Bearer(token) | Credential::OAuth { token, .. } => {
                (Some(format!("Bearer {token}")), None)
            }
            Credential::ClientCertificate(certificate) => {
                let identity =
                    ClientIdentity::from_parts(certificate.certificates, certificate.private_key)
                        .map_err(|error| {
                        RemoteError::new(RemoteErrorKind::Rejected, error.to_string())
                    })?;
                (None, Some(identity))
            }
        };
        let auth = auth
            .map(|auth| {
                let mut auth = HeaderValue::from_str(&auth).map_err(|_| {
                    RemoteError::new(
                        RemoteErrorKind::Rejected,
                        "the credential cannot be sent in an HTTP header",
                    )
                })?;
                auth.set_sensitive(true);
                Ok::<_, RemoteError>(auth)
            })
            .transpose()?;
        let config = Agent::config_builder()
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
        let agent = fluxmail_net::http::agent(network, identity.as_ref(), config);
        Ok(Self {
            agent,
            auth,
            interrupted: Arc::new(AtomicBool::new(false)),
            network: network.clone(),
            identity: identity.map(Arc::new),
            https_only,
            links: Arc::default(),
        })
    }

    /// `request` with the credential, when it travels in a header.
    fn signed<B>(&self, request: RequestBuilder<B>) -> RequestBuilder<B> {
        match &self.auth {
            Some(auth) => request.header("Authorization", auth.clone()),
            None => request,
        }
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
            links: Arc::clone(&self.links),
        })
    }

    /// Ends every call in flight and refuses new ones.
    pub(crate) fn shutdown(&self) {
        self.agent.clone().shutdown();
        for link in self
            .links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
        {
            link.close();
        }
    }

    /// The `Authorization` header value, when the credential travels in one.
    pub(crate) fn authorization(&self) -> Option<&HeaderValue> {
        self.auth.as_ref()
    }

    /// The network every connection of this client goes through.
    pub(crate) fn network(&self) -> &Network {
        &self.network
    }

    /// The TLS client certificate, when that is the credential.
    pub(crate) fn client_identity(&self) -> Option<&ClientIdentity> {
        self.identity.as_deref()
    }

    /// Whether plain-text URLs are refused.
    pub(crate) fn https_only(&self) -> bool {
        self.https_only
    }

    /// Has [`shutdown`](Self::shutdown) and an interruption close `link`
    /// too: a connection the agent does not own.
    pub(crate) fn register_link(&self, link: Arc<Link>) {
        self.links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(link);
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

    /// `GET url` as JSON: the whole body, and the URL that answered, after
    /// redirects.
    pub(crate) fn get_json(&self, url: &str) -> Result<(Vec<u8>, String), RemoteError> {
        let request = self
            .signed(self.agent.get(url))
            .header("Accept", "application/json")
            .config()
            .timeout_global(Some(CALL_TIMEOUT))
            .build();
        let mut response = checked(request.call()).map_err(|error| self.settle(error))?;
        let found_at = response.get_uri().to_string();
        let body = read_body(response.body_mut(), MAX_JSON).map_err(|error| self.settle(error))?;
        Ok((body, found_at))
    }

    /// `POST body` to the API URL; the whole answer.
    pub(crate) fn post_json(&self, url: &str, body: &[u8]) -> Result<Vec<u8>, RemoteError> {
        let request = self
            .signed(self.agent.post(url))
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
            .signed(self.agent.post(url))
            .header("Accept", "application/json")
            .content_type(content_type);
        let mut response = checked(request.send(data)).map_err(|error| self.settle(error))?;
        read_body(response.body_mut(), MAX_JSON).map_err(|error| self.settle(error))
    }

    /// Downloads a blob; `None` when it does not exist.
    pub(crate) fn download(&self, url: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        let request = self.signed(self.agent.get(url));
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

    /// Downloads at most `length` bytes of a blob from `offset`, with a
    /// `Range` request (RFC 9110 §14). A server that ignores the header
    /// answers `200` with the whole blob; it is cut here. `None` when the
    /// blob does not exist.
    pub(crate) fn download_range(
        &self,
        url: &str,
        offset: u64,
        length: u64,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        if length == 0 {
            return Ok(Some(Vec::new()));
        }
        let last = offset.saturating_add(length - 1);
        let request = self
            .signed(self.agent.get(url))
            .header("Range", format!("bytes={offset}-{last}"));
        let response = match request.call() {
            Ok(response) => response,
            Err(error) => return Err(self.settle(transport_error(&error))),
        };
        match response.status().as_u16() {
            404 | 410 => return Ok(None),
            // The range starts at or after the end of the blob.
            416 => return Ok(Some(Vec::new())),
            _ => {}
        }
        let partial = response.status().as_u16() == 206;
        let start = response
            .headers()
            .get("content-range")
            .and_then(|value| value.to_str().ok())
            .and_then(content_range_start);
        let mut response = checked(Ok(response)).map_err(|error| self.settle(error))?;
        if !partial {
            return read_body(response.body_mut(), MAX_BLOB)
                .map(|whole| Some(cut(whole, offset, length)))
                .map_err(|error| self.settle(error));
        }
        if start != Some(offset) {
            return Err(protocol(
                "the server answered a range request with another range",
            ));
        }
        read_body(response.body_mut(), length.min(MAX_BLOB))
            .map(Some)
            .map_err(|error| self.settle(error))
    }

    /// Opens a server-sent events stream. Every read waits at most
    /// `read_timeout`; there is no limit on the stream as a whole. A
    /// `last_event_id` has the server resume from there (`Last-Event-ID`).
    pub(crate) fn open_stream(
        &self,
        url: &str,
        read_timeout: Duration,
        last_event_id: Option<&str>,
    ) -> Result<Body, RemoteError> {
        let mut request = self
            .signed(self.agent.get(url))
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-cache");
        // A header value takes visible ASCII only; any other id is not one
        // the server could have sent.
        if let Some(id) =
            last_event_id.filter(|id| id.bytes().all(|byte| (0x20..0x7f).contains(&byte)))
        {
            request = request.header("Last-Event-ID", id);
        }
        let request = request
            .config()
            .timeout_per_read(Some(read_timeout))
            .build();
        let response = checked(request.call()).map_err(|error| self.settle(error))?;
        Ok(response.into_body())
    }
}

/// The first byte of a `Content-Range: bytes 100-199/1000` header.
fn content_range_start(value: &str) -> Option<u64> {
    let (unit, range) = value.trim().split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    range.split_once('-')?.0.trim().parse().ok()
}

/// The error of a call that another thread ended.
pub(crate) fn interrupted() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, "the session was interrupted")
}

/// Ends a [`Http`] client's calls from another thread.
struct Interrupter {
    agent: Agent,
    flag: Arc<AtomicBool>,
    links: Arc<Mutex<Vec<Arc<Link>>>>,
}

impl Interrupt for Interrupter {
    fn interrupt(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.agent.clone().shutdown();
        for link in self
            .links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            link.interrupt();
        }
    }
}

/// A successful response, or the error its status stands for.
fn checked(response: Result<Response<Body>, ureq::Error>) -> Result<Response<Body>, RemoteError> {
    let mut response = response.map_err(|error| transport_error(&error))?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(response);
    }
    let header = |name: &str| response.headers().get(name)?.to_str().ok();
    let retry_after =
        header("retry-after").and_then(|wait| parse_retry_after(wait, header("date")));
    let problem = read_problem(response.body_mut());
    let mut error = status_error(status, retry_after, problem.detail);
    if status == 400 && problem.too_many_at_once {
        error.kind = RemoteErrorKind::RateLimited;
        error.retry_after = retry_after;
    }
    Err(error)
}

/// The error for an unsuccessful HTTP status, with the server's own
/// explanation when it gave one. A status worth retrying later (throttling
/// and failing servers) carries the wait the server asked for, when it did:
/// `retry_after`.
pub(crate) fn status_error(
    status: u16,
    retry_after: Option<Duration>,
    detail: Option<String>,
) -> RemoteError {
    let kind = match status {
        401 | 403 => RemoteErrorKind::Rejected,
        429 => RemoteErrorKind::RateLimited,
        408 | 500..=599 => RemoteErrorKind::Unreachable,
        _ => RemoteErrorKind::Protocol,
    };
    let message = match detail {
        Some(detail) => format!("the server answered HTTP {status}: {detail}"),
        None => format!("the server answered HTTP {status}"),
    };
    let error = RemoteError::new(kind, message);
    let error = if kind == RemoteErrorKind::Unreachable {
        error.as_answer()
    } else {
        error
    };
    match retry_after {
        Some(wait) if matches!(status, 408 | 429 | 500..=599) => error.with_retry_after(wait),
        _ => error,
    }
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

/// What an error body says.
#[derive(Default)]
struct Explanation {
    /// The server's own words.
    detail: Option<String>,
    /// The request came while as many as the server allows were under way
    /// (the `limit` error of RFC 8620 §3.6.1): it goes through once one of
    /// them is done. The other limits are about the request itself.
    too_many_at_once: bool,
}

/// Reads an error body: the fields of a problem document (RFC 7807,
/// RFC 8620 §3.6.1), else the text itself, shortened.
fn read_problem(body: &mut Body) -> Explanation {
    let Ok(bytes) = body.with_config().limit(MAX_PROBLEM).read_to_vec() else {
        return Explanation::default();
    };
    let mut too_many_at_once = false;
    if let Ok(problem) = serde_json::from_slice::<Problem>(&bytes) {
        too_many_at_once = matches!(
            problem.limit.as_deref(),
            Some("maxConcurrentRequests" | "maxConcurrentUpload")
        );
        let parts: Vec<String> = [problem.kind, problem.title, problem.detail, problem.limit]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        if !parts.is_empty() {
            return Explanation {
                detail: Some(parts.join("; ")),
                too_many_at_once,
            };
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let text: String = text.trim().chars().take(200).collect();
    Explanation {
        detail: (!text.is_empty()).then_some(text),
        too_many_at_once,
    }
}

/// The error for a request that failed before or while the server answered.
fn transport_error(error: &ureq::Error) -> RemoteError {
    // A certificate nobody vouches for, with the fingerprint that pins it.
    if let Some(untrusted) = fluxmail_net::http::untrusted_certificate(error) {
        return RemoteError::new(RemoteErrorKind::UntrustedCertificate, untrusted.to_string());
    }
    match error {
        ureq::Error::RequireHttpsOnly(url) => protocol(format!(
            "the server sent a plain-text URL ({url}); only HTTPS is used"
        )),
        ureq::Error::BadUri(uri) => protocol(format!("the server sent a malformed URL: {uri}")),
        ureq::Error::Http(error) => protocol(format!("cannot build the HTTP request: {error}")),
        // Not an answer of the JMAP server: what became of the request is as
        // open as after a lost connection.
        ureq::Error::Protocol(error) => RemoteError::new(
            RemoteErrorKind::Unreachable,
            format!("malformed HTTP response: {error}"),
        ),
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
    use fluxmail_engine::ClientCertificate;

    use super::*;

    #[test]
    fn statuses_map_to_what_the_account_should_do() {
        assert_eq!(
            status_error(401, None, None).kind,
            RemoteErrorKind::Rejected
        );
        assert_eq!(
            status_error(403, None, None).kind,
            RemoteErrorKind::Rejected
        );
        assert_eq!(
            status_error(429, None, None).kind,
            RemoteErrorKind::RateLimited
        );
        assert_eq!(
            status_error(503, None, None).kind,
            RemoteErrorKind::Unreachable
        );
        assert_eq!(
            status_error(400, None, None).kind,
            RemoteErrorKind::Protocol
        );
        assert_eq!(
            status_error(413, None, None).kind,
            RemoteErrorKind::Protocol
        );
    }

    /// The error of an API request that a server answers with `answer`.
    fn failed_post(answer: &'static str) -> RemoteError {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            while !request.ends_with(b"{}") {
                let read = stream.read(&mut chunk).unwrap();
                assert_ne!(read, 0, "the request broke off");
                request.extend_from_slice(&chunk[..read]);
            }
            std::io::Write::write_all(&mut stream, answer.as_bytes()).unwrap();
        });
        let login = Login {
            username: "ada@example.com",
            credential: Credential::Password("hunter2"),
        };
        let http = Http::new(&Network::new(), &login, false).unwrap();
        let error = http.post_json(&url, b"{}").unwrap_err();
        server.join().unwrap();
        error
    }

    #[test]
    fn an_answer_that_is_not_http_leaves_the_outcome_open() {
        let error = failed_post("garbage in place of a status line\r\n\r\n");
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{error}");
    }

    #[test]
    fn a_request_over_the_concurrency_limit_may_be_tried_again() {
        let error = failed_post(
            "HTTP/1.1 400 Bad Request\r\nConnection: close\r\nRetry-After: 3\r\n\r\n\
             {\"type\":\"urn:ietf:params:jmap:error:limit\",\"limit\":\"maxConcurrentRequests\"}",
        );
        assert_eq!(error.kind, RemoteErrorKind::RateLimited, "{error}");
        assert_eq!(error.retry_after, Some(Duration::from_secs(3)));

        let error = failed_post(
            "HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n\
             {\"type\":\"urn:ietf:params:jmap:error:limit\",\"limit\":\"maxSizeRequest\"}",
        );
        assert_eq!(error.kind, RemoteErrorKind::Protocol, "{error}");
    }

    #[test]
    fn a_content_range_names_its_first_byte() {
        assert_eq!(content_range_start("bytes 100-199/1000"), Some(100));
        assert_eq!(content_range_start(" BYTES 0-0/*"), Some(0));
        assert_eq!(content_range_start("items 1-2/3"), None);
        assert_eq!(content_range_start("bytes */1000"), None);
        assert_eq!(content_range_start("bytes"), None);
    }

    #[test]
    fn the_credential_never_shows_in_debug_output() {
        let login = Login {
            username: "ada@example.com",
            credential: Credential::Password("hunter2"),
        };
        let http = Http::new(&Network::new(), &login, true).unwrap();
        assert!(!format!("{http:?}").contains("hunter2"));
        assert_eq!(
            http.auth.as_ref().unwrap().to_str().unwrap(),
            format!("Basic {}", STANDARD.encode("ada@example.com:hunter2"))
        );
    }

    #[test]
    fn a_bearer_token_is_sent_as_is() {
        let login = Login {
            username: "ada@example.com",
            credential: Credential::Bearer("ya29.token"),
        };
        let http = Http::new(&Network::new(), &login, true).unwrap();
        assert_eq!(
            http.auth.as_ref().unwrap().to_str().unwrap(),
            "Bearer ya29.token"
        );
    }

    #[test]
    fn a_client_certificate_signs_in_without_an_authorization_header() {
        let certified = rcgen::generate_simple_self_signed(vec!["ada.test".to_owned()]).unwrap();
        let private_key = certified.signing_key.serialize_pem();
        let login = Login {
            username: "ada@example.com",
            credential: Credential::ClientCertificate(ClientCertificate {
                certificates: certified.cert.der(),
                private_key: &private_key,
            }),
        };
        let http = Http::new(&Network::new(), &login, true).unwrap();
        assert!(http.auth.is_none());
        assert!(!format!("{http:?}").contains("PRIVATE KEY"));
    }

    #[test]
    fn an_unusable_client_certificate_is_rejected_up_front() {
        let login = Login {
            username: "ada@example.com",
            credential: Credential::ClientCertificate(ClientCertificate {
                certificates: b"",
                private_key: "",
            }),
        };
        let error = Http::new(&Network::new(), &login, true).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
    }

    #[test]
    fn a_credential_that_breaks_the_header_is_rejected_up_front() {
        let login = Login {
            username: "ada@example.com",
            credential: Credential::Bearer("line\nbreak"),
        };
        let error = Http::new(&Network::new(), &login, true).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
    }
}
