//! HTTPS to Microsoft Graph: one `ureq` agent per session on the shared
//! network, the bearer token on every request, and Graph's failures mapped
//! to [`RemoteError`]s.

use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{Interrupt, RemoteError, RemoteErrorKind, parse_retry_after};
use fluxmail_net::Network;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::http::request::Builder;
use ureq::http::{Method, Request};
use ureq::{Agent, AsSendBody};

use crate::batch::Pause;

/// The largest body read: a raw message is at most 150 MB on Exchange Online.
const MAX_BODY: u64 = 256 * 1024 * 1024;

/// How long one socket read or write may block.
const IO_TIMEOUT: Duration = Duration::from_secs(90);

/// How long a connection attempt may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Opts every request in to ids that survive a move between folders
/// (`Prefer: IdType="ImmutableId"`); a move then returns the same id.
pub(crate) const IMMUTABLE_IDS: &str = "IdType=\"ImmutableId\"";

/// A path segment: everything but unreserved characters is escaped.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// A query value: OData's punctuation (`$ ( ) ' , : / @ =`) stays readable.
/// `=` is legal inside a value, and Graph's own documentation writes
/// `$expand=singleValueExtendedProperties($filter=…)` with it bare.
const VALUE: &AsciiSet = &SEGMENT
    .remove(b'$')
    .remove(b'(')
    .remove(b')')
    .remove(b'\'')
    .remove(b',')
    .remove(b':')
    .remove(b'/')
    .remove(b'@')
    .remove(b'=');

/// `id` as one path segment.
pub(crate) fn segment(id: &str) -> String {
    utf8_percent_encode(id, SEGMENT).to_string()
}

/// `text` as a query value.
pub(crate) fn value(text: &str) -> String {
    utf8_percent_encode(text, VALUE).to_string()
}

/// What a request sends.
pub(crate) enum Body<'a> {
    Empty,
    Json(&'a Value),
    /// A base64 MIME message (`Content-Type: text/plain`).
    Mime(&'a str),
    /// Raw bytes of the given media type (`image/jpeg`): a contact's photo.
    Bytes(&'a str, &'a [u8]),
}

/// What Graph answered.
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
    retry_after: Option<String>,
    date: Option<String>,
    content_type: Option<String>,
}

impl Reply {
    pub(crate) fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// `self` when the status says success, else the error it means.
    pub(crate) fn ok(self) -> Result<Self, RemoteError> {
        if self.is_success() {
            Ok(self)
        } else {
            Err(self.error())
        }
    }

    pub(crate) fn error(&self) -> RemoteError {
        let body = serde_json::from_slice::<Value>(&self.body).ok();
        failure(self.status, self.retry_after(), body.as_ref())
    }

    /// The wait the `Retry-After` header asks for, counted from the
    /// answer's own `Date` when it names a date.
    pub(crate) fn retry_after(&self) -> Option<Duration> {
        parse_retry_after(self.retry_after.as_deref()?, self.date.as_deref())
    }

    /// The answer's `Date` header, as sent.
    pub(crate) fn date(&self) -> Option<&str> {
        self.date.as_deref()
    }

    /// The answer's `Content-Type` header without its parameters, as sent.
    pub(crate) fn content_type(&self) -> Option<&str> {
        let text = self.content_type.as_deref()?;
        Some(text.split(';').next().unwrap_or(text).trim())
    }

    /// Graph's error code (`ErrorItemNotFound`), lowercased, when the body
    /// has one.
    pub(crate) fn error_code(&self) -> Option<String> {
        let body = serde_json::from_slice::<Value>(&self.body).ok()?;
        error_code(&body)
    }

    /// Whether Graph says it no longer knows the state a delta link
    /// carries (HTTP 410, or a `syncStateNotFound`-like error code).
    pub(crate) fn is_expired_delta(&self) -> bool {
        self.status == 410
            || (matches!(self.status, 400 | 404)
                && self
                    .error_code()
                    .is_some_and(|code| code.contains("syncstate") || code.contains("resync")))
    }

    /// The body as `T`.
    pub(crate) fn json<T: DeserializeOwned>(&self) -> Result<T, RemoteError> {
        serde_json::from_slice(&self.body)
            .map_err(|error| protocol(format!("Graph answered unexpected JSON: {error}")))
    }
}

/// A [`RemoteErrorKind::Protocol`] error.
pub(crate) fn protocol(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

/// A [`RemoteErrorKind::Unsupported`] error: Graph cannot do what was asked,
/// however often it is asked.
pub(crate) fn unsupported(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unsupported, message)
}

/// Graph's error code in an error body, lowercased.
pub(crate) fn error_code(body: &Value) -> Option<String> {
    Some(body.pointer("/error/code")?.as_str()?.to_ascii_lowercase())
}

/// The error a failed status means: 401 is a refused token, 408, 429 and 5xx
/// a server worth retrying later (after the wait Graph asks for, when it
/// does), the rest a request Graph refused. `body` is Graph's error object,
/// when it sent one.
pub(crate) fn failure(
    status: u16,
    retry_after: Option<Duration>,
    body: Option<&Value>,
) -> RemoteError {
    let code = body
        .and_then(|body| body.pointer("/error/code"))
        .and_then(Value::as_str);
    let text = body
        .and_then(|body| body.pointer("/error/message"))
        .and_then(Value::as_str);
    let mut detail = String::new();
    for part in [code, text].into_iter().flatten() {
        detail.push_str(": ");
        detail.push_str(part);
    }

    let error = match status {
        401 => RemoteError::new(
            RemoteErrorKind::Rejected,
            format!("Graph rejected the access token (HTTP 401){detail}"),
        ),
        429 | 503 => {
            let wait = match retry_after {
                Some(wait) => format!("retry after {} s", wait.as_secs()),
                None => "retry later".to_owned(),
            };
            let (kind, what) = if status == 429 {
                (RemoteErrorKind::RateLimited, "is throttling this client")
            } else {
                (RemoteErrorKind::Unreachable, "is unavailable")
            };
            let error = RemoteError::new(
                kind,
                format!("Graph {what} (HTTP {status}); {wait}{detail}"),
            );
            if status == 503 {
                error.as_answer()
            } else {
                error
            }
        }
        // A request that timed out may have reached Exchange all the same.
        408 | 500..=599 => RemoteError::new(
            RemoteErrorKind::Unreachable,
            format!("Graph failed (HTTP {status}){detail}"),
        )
        .as_answer(),
        _ => protocol(format!("Graph answered HTTP {status}{detail}")),
    };
    match retry_after {
        Some(wait) if matches!(status, 408 | 429 | 500..=599) => error.with_retry_after(wait),
        _ => error,
    }
}

/// Ends a session from another thread by shutting its sockets and ending
/// the waits between repeated requests.
struct Interrupter {
    agent: Agent,
    pause: Arc<Pause>,
}

impl Interrupt for Interrupter {
    fn interrupt(&self) {
        self.pause.stop();
        self.agent.clone().shutdown();
    }
}

/// One session's connection to Graph.
pub(crate) struct Http {
    agent: Agent,
    /// `https://graph.microsoft.com/v1.0`: what request targets hang off.
    api: String,
    /// `https://graph.microsoft.com`: where the links Graph hands out must
    /// point, since the token goes wherever a request goes.
    origin: String,
    /// The mailbox the session works on, under the API root: `/me`, or
    /// `/users/{address}` for a shared one.
    mailbox: String,
    /// The shared mailbox's address, as given.
    shared: Option<String>,
    authorization: String,
    /// The waits between repeated batch requests.
    pub(crate) pause: Arc<Pause>,
}

impl Http {
    /// A client whose connections run through `network`. `api`: the
    /// versioned root (`https://graph.microsoft.com/v1.0`). `mailbox`: the
    /// address of a shared mailbox to work on, empty for the signed-in
    /// person's own. `https_only` is off for loopback tests alone.
    pub(crate) fn new(
        network: &Network,
        api: &str,
        token: &str,
        https_only: bool,
        mailbox: &str,
    ) -> Self {
        let config = Agent::config_builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_per_read(Some(IO_TIMEOUT))
            .timeout_per_write(Some(IO_TIMEOUT))
            .https_only(https_only)
            // The token must never follow a redirect to another host.
            .max_redirects(0)
            .http_status_as_error(false);
        let api = api.trim_end_matches('/').to_owned();
        let origin = api
            .find("://")
            .and_then(|scheme| {
                let host = scheme.checked_add(3)?;
                let end = api.get(host..)?.find('/')?;
                api.get(..host.checked_add(end)?)
            })
            .unwrap_or(&api)
            .to_owned();
        Self {
            agent: fluxmail_net::http::agent(network, None, config),
            api,
            origin,
            mailbox: if mailbox.is_empty() {
                "/me".to_owned()
            } else {
                format!("/users/{}", segment(mailbox))
            },
            shared: (!mailbox.is_empty()).then(|| mailbox.to_owned()),
            authorization: format!("Bearer {token}"),
            pause: Arc::new(Pause::default()),
        }
    }

    /// A handle that ends this connection from another thread.
    pub(crate) fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::new(Interrupter {
            agent: self.agent.clone(),
            pause: Arc::clone(&self.pause),
        })
    }

    /// Closes the connection; every later request fails.
    pub(crate) fn close(&self) {
        self.pause.stop();
        self.agent.clone().shutdown();
    }

    /// The URL of `target`, a path and query under the API root
    /// (`/me/mailFolders?$top=10`).
    pub(crate) fn url(&self, target: &str) -> String {
        format!("{}{target}", self.api)
    }

    /// `tail` (`/mailFolders`, `/messages/{id}`) under the mailbox the
    /// session works on, as a target for [`Self::get`] and the like.
    pub(crate) fn under(&self, tail: &str) -> String {
        format!("{}{tail}", self.mailbox)
    }

    /// The shared mailbox the session works on, `None` for the signed-in
    /// person's own.
    pub(crate) fn shared_mailbox(&self) -> Option<&str> {
        self.shared.as_deref()
    }

    /// `link` (a `nextLink` or `deltaLink` from Graph) without the origin:
    /// what the engine stores as state.
    pub(crate) fn state_of(&self, link: &str) -> Result<String, RemoteError> {
        match link.strip_prefix(self.origin.as_str()) {
            Some(rest) if rest.starts_with('/') => Ok(rest.to_owned()),
            _ => Err(protocol(format!(
                "Graph sent a link to another host: {link}"
            ))),
        }
    }

    /// The URL a stored state stands for. A state that is not a path on
    /// Graph's own origin is refused: it would send the token elsewhere.
    pub(crate) fn link_of(&self, state: &str) -> Result<String, RemoteError> {
        if state.starts_with('/') && !state.starts_with("//") {
            Ok(format!("{}{state}", self.origin))
        } else {
            Err(protocol("the sync state is not one Graph issued"))
        }
    }

    /// GETs `target` under the API root.
    pub(crate) fn get(&self, target: &str, page: Option<u32>) -> Result<Reply, RemoteError> {
        self.get_url(&self.url(target), page)
    }

    /// GETs an absolute URL (a link from [`Self::link_of`]). `page` asks for
    /// at most that many items per page.
    pub(crate) fn get_url(&self, url: &str, page: Option<u32>) -> Result<Reply, RemoteError> {
        self.send(Method::GET, url, &Body::Empty, page)
    }

    /// GETs the next page of a collection: `link` is the `@odata.nextLink`
    /// Graph gave, which must point at Graph itself.
    pub(crate) fn follow(&self, link: &str, page: Option<u32>) -> Result<Reply, RemoteError> {
        self.state_of(link)?;
        self.get_url(link, page)
    }

    /// Sends `body` as JSON to `target` under the API root.
    pub(crate) fn send_json(
        &self,
        method: Method,
        target: &str,
        body: &Value,
    ) -> Result<Reply, RemoteError> {
        self.send(method, &self.url(target), &Body::Json(body), None)
    }

    /// Sends a request without a body to `target` under the API root.
    pub(crate) fn send_empty(&self, method: Method, target: &str) -> Result<Reply, RemoteError> {
        self.send(method, &self.url(target), &Body::Empty, None)
    }

    /// PUTs `bytes`, the range `start..start + bytes.len()` of an upload of
    /// `total` bytes, to the URL of an upload session. Graph gives that URL
    /// on another host with its authorization built in, so no `Authorization`
    /// header goes along: the access token reaches Graph only.
    pub(crate) fn upload(
        &self,
        url: &str,
        bytes: &[u8],
        start: usize,
        total: usize,
    ) -> Result<Reply, RemoteError> {
        let last = start
            .checked_add(bytes.len())
            .and_then(|end| end.checked_sub(1))
            .ok_or_else(|| protocol("an upload range cannot be empty"))?;
        let builder = Request::builder()
            .method(Method::PUT)
            .uri(url)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Range", format!("bytes {start}-{last}/{total}"));
        self.run(builder, bytes)
    }

    /// Asks an upload session (by its URL, again without the token) which
    /// byte it expects next.
    pub(crate) fn upload_status(&self, url: &str) -> Result<Reply, RemoteError> {
        self.run(Request::builder().method(Method::GET).uri(url), ())
    }

    /// Sends one request and reads the whole answer, whatever its status.
    pub(crate) fn send(
        &self,
        method: Method,
        url: &str,
        body: &Body<'_>,
        page: Option<u32>,
    ) -> Result<Reply, RemoteError> {
        let prefer = match page {
            Some(page) => format!("{IMMUTABLE_IDS}, odata.maxpagesize={page}"),
            None => IMMUTABLE_IDS.to_owned(),
        };
        let posts = method == Method::POST;
        let builder = Request::builder()
            .method(method)
            .uri(url)
            .header("Authorization", &self.authorization)
            .header("Prefer", prefer);
        let reply = match body {
            // Graph requires `Content-Length: 0` of a POST without a body;
            // for `()` an empty chunked one would be sent.
            Body::Empty if posts => self.run(builder, [].as_slice())?,
            Body::Empty => self.run(builder, ())?,
            Body::Json(json) => {
                let bytes = serde_json::to_vec(json)
                    .map_err(|error| protocol(format!("cannot encode a request: {error}")))?;
                self.run(
                    builder.header("Content-Type", "application/json"),
                    bytes.as_slice(),
                )?
            }
            Body::Mime(text) => self.run(
                builder.header("Content-Type", "text/plain"),
                text.as_bytes(),
            )?,
            Body::Bytes(media_type, bytes) => {
                self.run(builder.header("Content-Type", *media_type), *bytes)?
            }
        };
        Ok(reply)
    }

    /// Runs a request with `body` as the payload.
    fn run<B: AsSendBody>(&self, builder: Builder, body: B) -> Result<Reply, RemoteError> {
        let request = builder
            .body(body)
            .map_err(|error| protocol(format!("cannot build a request: {error}")))?;
        let mut response = self.agent.run(request).map_err(transport)?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let date = response
            .headers()
            .get("date")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_vec()
            .map_err(transport)?;
        Ok(Reply {
            status,
            body,
            retry_after,
            date,
            content_type,
        })
    }
}

/// A request that never got an answer: the connection is gone (or was ended
/// on purpose), except for what is wrong with the request itself.
fn transport(error: ureq::Error) -> RemoteError {
    // A certificate nobody vouches for, with the fingerprint that pins it.
    if let Some(untrusted) = fluxmail_net::http::untrusted_certificate(&error) {
        return RemoteError::new(RemoteErrorKind::UntrustedCertificate, untrusted.to_string());
    }
    let kind = match error {
        ureq::Error::BodyExceedsLimit(_) | ureq::Error::BadUri(_) | ureq::Error::Http(_) => {
            RemoteErrorKind::Protocol
        }
        _ => RemoteErrorKind::Unreachable,
    };
    RemoteError::new(kind, format!("Graph request failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http() -> Http {
        http_for("")
    }

    fn http_for(mailbox: &str) -> Http {
        Http::new(
            &Network::new(),
            "https://graph.microsoft.com/v1.0/",
            "token",
            true,
            mailbox,
        )
    }

    #[test]
    fn targets_hang_off_the_signed_in_person_or_a_shared_mailbox() {
        let own = http();
        assert_eq!(own.under("/mailFolders"), "/me/mailFolders");
        assert_eq!(own.shared_mailbox(), None);

        let shared = http_for("support+eu@example.com");
        assert_eq!(
            shared.under("/messages/m1"),
            "/users/support%2Beu%40example.com/messages/m1"
        );
        assert_eq!(shared.shared_mailbox(), Some("support+eu@example.com"));
        assert_eq!(
            shared.url(&shared.under("/sendMail")),
            "https://graph.microsoft.com/v1.0/users/support%2Beu%40example.com/sendMail"
        );
    }

    #[test]
    fn only_a_state_graph_no_longer_knows_is_an_expired_delta() {
        let reply = |status: u16, code: &str| Reply {
            status,
            body: serde_json::to_vec(&serde_json::json!({"error": {"code": code}})).unwrap(),
            retry_after: None,
            date: None,
            content_type: None,
        };
        assert!(reply(410, "Gone").is_expired_delta());
        assert!(reply(400, "syncStateNotFound").is_expired_delta());
        assert!(reply(404, "ResyncRequired").is_expired_delta());
        assert!(!reply(404, "ErrorItemNotFound").is_expired_delta());
        assert!(!reply(500, "syncStateNotFound").is_expired_delta());
        assert!(!reply(200, "").is_expired_delta());
    }

    #[test]
    fn escapes_ids_but_keeps_odata_punctuation_in_values() {
        assert_eq!(segment("AAMk=/+x-y_z"), "AAMk%3D%2F%2Bx-y_z");
        assert_eq!(
            value("receivedDateTime lt 2024-05-01T08:30:00Z"),
            "receivedDateTime%20lt%202024-05-01T08:30:00Z"
        );
        assert_eq!(value("a&b='c'"), "a%26b='c'");
    }

    #[test]
    fn links_round_trip_through_state_and_stay_on_the_origin() {
        let http = http();
        let link = "https://graph.microsoft.com/v1.0/users('u')/mailFolders('f')/messages/delta?$deltatoken=abc";
        let state = http.state_of(link).unwrap();
        assert_eq!(
            state,
            "/v1.0/users('u')/mailFolders('f')/messages/delta?$deltatoken=abc"
        );
        assert_eq!(http.link_of(&state).unwrap(), link);

        assert!(http.state_of("https://evil.example/v1.0/x").is_err());
        assert!(
            http.state_of("https://graph.microsoft.com.evil.example/x")
                .is_err()
        );
        for bad in [
            "@evil.example/x",
            "//evil.example/x",
            "https://evil.example/",
            "",
        ] {
            assert!(http.link_of(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn failures_carry_what_graph_said() {
        let body = serde_json::json!({"error": {"code": "ErrorItemNotFound", "message": "gone"}});
        let error = failure(404, None, Some(&body));
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("ErrorItemNotFound: gone"));

        assert_eq!(failure(401, None, None).kind, RemoteErrorKind::Rejected);
        let throttled = failure(429, Some(Duration::from_secs(17)), None);
        assert_eq!(throttled.kind, RemoteErrorKind::RateLimited);
        assert!(throttled.message.contains("retry after 17 s"));
        assert_eq!(throttled.retry_after, Some(Duration::from_secs(17)));
        assert!(failure(429, None, None).message.contains("retry later"));
        assert_eq!(failure(429, None, None).retry_after, None);
        assert_eq!(
            failure(503, Some(Duration::from_secs(3)), None).kind,
            RemoteErrorKind::Unreachable
        );
        assert_eq!(failure(502, None, None).kind, RemoteErrorKind::Unreachable);
    }

    #[test]
    fn a_retry_date_counts_from_the_date_the_answer_carries() {
        let reply = |date: Option<&str>| Reply {
            status: 429,
            body: Vec::new(),
            retry_after: Some("Sun, 06 Nov 1994 08:51:07 GMT".to_owned()),
            date: date.map(str::to_owned),
            content_type: None,
        };

        let dated = reply(Some("Sun, 06 Nov 1994 08:49:37 GMT")).error();
        assert_eq!(dated.retry_after, Some(Duration::from_secs(90)));
        assert!(dated.message.contains("retry after 90 s"));
        // Counting from this machine's clock instead would be a guess.
        assert_eq!(reply(None).error().retry_after, None);
    }
}
