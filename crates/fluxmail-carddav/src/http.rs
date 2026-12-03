//! The HTTP side of a session: one `ureq` agent on the shared network, the
//! credential, redirects that stay on the server's host, and the mapping of
//! HTTP and transport failures to [`RemoteError`]s.

use std::io::Read;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{Credential, Login, RemoteError, RemoteErrorKind, parse_retry_after};
use fluxmail_net::{ClientIdentity, Network};
use ureq::http::{HeaderValue, Method, Request};
use ureq::{Agent, Body};

use crate::url::{origin, resolve, same_origin};

/// How long a name lookup may take.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a TCP and TLS connect may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the server may stay silent mid-request or mid-answer.
const IO_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest a call may take as a whole.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Redirects followed per request (`/.well-known/carddav` to the service).
const MAX_REDIRECTS: u32 = 5;
/// The largest answer read.
const MAX_BODY: u64 = 64 * 1024 * 1024;
/// How much of an error body is kept for the message.
const MAX_EXPLANATION: usize = 200;

pub(crate) fn protocol(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

/// What the server answered, whatever its status.
#[derive(Debug)]
pub(crate) struct Reply {
    pub(crate) status: u16,
    /// The `ETag` header.
    pub(crate) etag: Option<String>,
    location: Option<String>,
    retry_after: Option<Duration>,
    pub(crate) body: Vec<u8>,
}

impl Reply {
    /// The error this answer's status stands for.
    pub(crate) fn error(&self) -> RemoteError {
        let kind = match self.status {
            401 => RemoteErrorKind::Rejected,
            // The login is fine; this resource refuses it (a read-only book).
            403 => RemoteErrorKind::Denied,
            507 => RemoteErrorKind::OverQuota,
            408 | 429 | 500..=599 => RemoteErrorKind::Unreachable,
            _ => RemoteErrorKind::Protocol,
        };
        let status = self.status;
        let message = match explanation(&self.body) {
            Some(detail) => format!("the server answered HTTP {status}: {detail}"),
            None => format!("the server answered HTTP {status}"),
        };
        let error = RemoteError::new(kind, message);
        match self.retry_after {
            Some(wait) if kind == RemoteErrorKind::Unreachable => error.with_retry_after(wait),
            _ => error,
        }
    }

    /// This answer when its status is `status`, else its error.
    pub(crate) fn expect(self, status: u16) -> Result<Self, RemoteError> {
        if self.status == status {
            Ok(self)
        } else {
            Err(self.error())
        }
    }
}

/// What an error body says: the precondition a WebDAV `error` element names
/// (RFC 4918 §16), else the text, shortened.
fn explanation(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with('<') {
        return crate::xml::precondition(text);
    }
    Some(text.chars().take(MAX_EXPLANATION).collect())
}

/// One signed-in HTTP client, bound to the server it was set up for.
pub(crate) struct Http {
    agent: Agent,
    /// The URL the account was set up with: the only host that is talked to.
    home: String,
    /// The `Authorization` header value; none when a TLS client certificate
    /// is what proves who signs in.
    auth: Option<HeaderValue>,
}

impl Http {
    /// A client whose connections run through `network`, that signs in with
    /// `login` at `home` and nowhere else. `https_only` refuses plain-text
    /// URLs.
    pub(crate) fn new(
        network: &Network,
        home: &str,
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
            .allow_non_standard_methods(true)
            .http_status_as_error(false)
            // Redirects are followed here, so that the method and the body
            // survive them and the credential never leaves the host.
            .max_redirects(0)
            .timeout_resolve(Some(RESOLVE_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_per_read(Some(IO_TIMEOUT))
            .timeout_per_write(Some(IO_TIMEOUT))
            .timeout_global(Some(CALL_TIMEOUT))
            .max_idle_connections(2)
            .max_idle_connections_per_host(2);
        let agent = fluxmail_net::http::agent(network, identity.as_ref(), config);
        Ok(Self {
            agent,
            home: home.to_owned(),
            auth,
        })
    }

    /// Ends every connection of this client.
    pub(crate) fn close(&self) {
        self.agent.clone().shutdown();
    }

    /// Refuses a URL on another server than the one the account is set up
    /// for.
    fn allowed(&self, url: &str) -> Result<(), RemoteError> {
        if !same_origin(url, &self.home) {
            return Err(protocol(format!(
                "the server points to {}, which is not {}; only the server the address book is set up with is used",
                origin(url).unwrap_or(url),
                origin(&self.home).unwrap_or(&self.home),
            )));
        }
        Ok(())
    }

    /// Sends `method` to `url` with `headers` and `body`, following
    /// redirects to the same server. Whatever the status, it is returned.
    pub(crate) fn call(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Reply, RemoteError> {
        let method = Method::from_bytes(method.as_bytes())
            .map_err(|_| protocol(format!("{method} is not an HTTP method")))?;
        let mut target = url.to_owned();
        for _ in 0..=MAX_REDIRECTS {
            self.allowed(&target)?;
            let reply = self.once(&method, &target, headers, body)?;
            if matches!(reply.status, 301 | 302 | 307 | 308)
                && let Some(location) = &reply.location
            {
                target = resolve(&target, location);
                continue;
            }
            return Ok(reply);
        }
        Err(protocol("the server redirects in circles"))
    }

    fn once(
        &self,
        method: &Method,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Reply, RemoteError> {
        let mut builder = Request::builder().method(method.clone()).uri(url);
        if let Some(auth) = &self.auth {
            builder = builder.header("Authorization", auth.clone());
        }
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = builder
            .body(body)
            .map_err(|error| protocol(format!("cannot build the HTTP request: {error}")))?;
        let mut response = self.agent.run(request).map_err(|error| transport(&error))?;
        let header = |name: &str| response.headers().get(name)?.to_str().ok();
        let etag = header("etag").map(str::to_owned);
        let location = header("location").map(str::to_owned);
        let retry_after =
            header("retry-after").and_then(|wait| parse_retry_after(wait, header("date")));
        let status = response.status().as_u16();
        let body = read_body(response.body_mut())?;
        Ok(Reply {
            status,
            etag,
            location,
            retry_after,
            body,
        })
    }
}

/// The error for a request that failed before or while the server answered.
fn transport(error: &ureq::Error) -> RemoteError {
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
        ureq::Error::Protocol(error) => protocol(format!("malformed HTTP response: {error}")),
        ureq::Error::BodyExceedsLimit(limit) => {
            protocol(format!("the response is larger than {limit} bytes"))
        }
        other => RemoteError::new(RemoteErrorKind::Unreachable, other.to_string()),
    }
}

/// The whole body, at most [`MAX_BODY`] bytes.
fn read_body(body: &mut Body) -> Result<Vec<u8>, RemoteError> {
    let hint = body
        .content_length()
        .filter(|length| *length <= MAX_BODY)
        .and_then(|length| usize::try_from(length).ok())
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(hint);
    body.with_config()
        .limit(MAX_BODY)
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
