//! The HTTP side of a session: one `ureq` agent on the shared network, the
//! credential, redirects that stay on the server's host, and the mapping of
//! HTTP and transport failures to [`RemoteError`]s.
//!
//! A password goes out as Basic until the server answers `401` with a
//! challenge for something stronger: `Digest` (RFC 7616; MD5 and SHA-256,
//! `qop=auth`) or `NTLM` (NTLMv2). The scheme the server asked for is kept
//! for the requests after. NTLM authenticates the connection, so its three
//! messages must travel on one: the agent keeps one idle connection per
//! server, and an exchange holds the client until it is done.

use std::io::Read;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::sasl::Nonce;
use fluxmail_engine::sasl::ntlm::Ntlm;
use fluxmail_engine::{Credential, Login, RemoteError, RemoteErrorKind, parse_retry_after};
use fluxmail_net::{ClientIdentity, Network};
use ureq::http::{HeaderValue, Method, Request};
use ureq::{Agent, Body};

use crate::auth::{self, Challenge, Digest};
use crate::url::{origin, request_target, resolve, same_origin};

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
    /// What a `401` asks for.
    challenges: Vec<Challenge>,
    /// The server ends the connection after this answer.
    closes: bool,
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
        let mut error = RemoteError::new(kind, message);
        // The server failed at what was asked, which can be one card alone.
        // A gateway's 502 to 504 are the server being away.
        if status == 500 {
            error = error.as_answer();
        }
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
    /// The name and password, when the server may ask for a scheme that
    /// needs them (Digest, NTLM) instead of Basic.
    secret: Option<Secret>,
    /// What the server asked for so far.
    scheme: Mutex<Scheme>,
    /// Held by an NTLM exchange, whose messages need the connection to
    /// themselves.
    exchange: Mutex<()>,
}

struct Secret {
    username: String,
    password: String,
}

/// How requests are signed.
#[derive(Debug, Clone)]
enum Scheme {
    /// With `Http::auth`: Basic or Bearer, the way a server that has asked
    /// for nothing else gets it.
    Preset,
    Digest(Digest),
    Ntlm,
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
        let mut secret = None;
        let (auth, identity) = match login.credential {
            Credential::Password(password) => {
                let pair = format!("{}:{password}", login.username);
                secret = Some(Secret {
                    username: login.username.to_owned(),
                    password: password.to_owned(),
                });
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
            // One, so that the next request finds the connection an NTLM
            // message was sent on.
            .max_idle_connections(1)
            .max_idle_connections_per_host(1);
        let agent = fluxmail_net::http::agent(network, identity.as_ref(), config);
        Ok(Self {
            agent,
            home: home.to_owned(),
            auth,
            secret,
            scheme: Mutex::new(Scheme::Preset),
            exchange: Mutex::new(()),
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
            let reply = self.authorized(&method, &target, headers, body)?;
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

    /// The request, signed the way the server wants it, and, when it
    /// answers `401` with a challenge this client can meet, again.
    fn authorized(
        &self,
        method: &Method,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Reply, RemoteError> {
        let Some(secret) = &self.secret else {
            return self.send(method, url, headers, body, self.auth.clone());
        };
        if matches!(*self.scheme(), Scheme::Ntlm) {
            return self.ntlm(secret, method, url, headers, body);
        }
        let auth = self.signed(secret, method, url)?;
        let mut reply = self.send(method, url, headers, body, auth)?;
        // At most a new nonce after the first challenge, and another after
        // a stale one.
        for _ in 0..2 {
            if reply.status != 401 {
                break;
            }
            let digest = Digest::pick(&reply.challenges);
            let signed_with_digest = matches!(*self.scheme(), Scheme::Digest(_));
            if let Some((digest, stale)) = digest
                && (stale || !signed_with_digest)
            {
                *self.scheme() = Scheme::Digest(digest);
                let auth = self.signed(secret, method, url)?;
                reply = self.send(method, url, headers, body, auth)?;
            } else if !signed_with_digest
                && reply
                    .challenges
                    .iter()
                    .any(|challenge| challenge.scheme == "ntlm")
            {
                *self.scheme() = Scheme::Ntlm;
                return self.ntlm(secret, method, url, headers, body);
            } else {
                break;
            }
        }
        Ok(reply)
    }

    fn scheme(&self) -> std::sync::MutexGuard<'_, Scheme> {
        self.scheme.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The `Authorization` header for a request under the scheme in use.
    fn signed(
        &self,
        secret: &Secret,
        method: &Method,
        url: &str,
    ) -> Result<Option<HeaderValue>, RemoteError> {
        let mut scheme = self.scheme();
        let Scheme::Digest(digest) = &mut *scheme else {
            return Ok(self.auth.clone());
        };
        let mut random = [0u8; 16];
        getrandom::fill(&mut random)
            .map_err(|_| protocol("the system has no random numbers for a Digest nonce"))?;
        let cnonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let header = digest.authorization(
            &secret.username,
            &secret.password,
            method.as_str(),
            &request_target(url),
            &cnonce,
        );
        sensitive(HeaderValue::from_bytes(header.as_bytes())).map(Some)
    }

    /// The three messages of an NTLM login in front of the request: the
    /// first and the server's challenge go with the request's method and no
    /// body, the last with the request itself, all on one connection.
    fn ntlm(
        &self,
        secret: &Secret,
        method: &Method,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Reply, RemoteError> {
        let _exchange = self.exchange.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ntlm = Ntlm::new(&secret.username, &secret.password, Nonce::Random)?;
        let negotiate = ntlm.respond(&[])?;
        let first = self.send(method, url, headers, &[], ntlm_header(&negotiate)?)?;
        let challenge = first
            .challenges
            .iter()
            .find(|challenge| challenge.scheme == "ntlm")
            .and_then(|challenge| challenge.token.as_deref());
        let (401, Some(challenge)) = (first.status, challenge) else {
            // Signed in already, or refused outright.
            return Ok(first);
        };
        if first.closes {
            return Err(protocol(
                "the server ends the connection after its NTLM challenge, so NTLM cannot complete",
            ));
        }
        let challenge = STANDARD
            .decode(challenge)
            .map_err(|_| protocol("the server's NTLM challenge is not base64"))?;
        let authenticate = ntlm.respond(&challenge)?;
        self.send(method, url, headers, body, ntlm_header(&authenticate)?)
    }

    fn send(
        &self,
        method: &Method,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
        auth: Option<HeaderValue>,
    ) -> Result<Reply, RemoteError> {
        let mut builder = Request::builder().method(method.clone()).uri(url);
        if let Some(auth) = auth {
            builder = builder.header("Authorization", auth);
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
        let closes = header("connection").is_some_and(|value| {
            value
                .split(',')
                .any(|option| option.trim().eq_ignore_ascii_case("close"))
        });
        let status = response.status().as_u16();
        let challenges = if status == 401 {
            auth::challenges(
                response
                    .headers()
                    .get_all("www-authenticate")
                    .iter()
                    .filter_map(|value| value.to_str().ok()),
            )
        } else {
            Vec::new()
        };
        let body = read_body(response.body_mut())?;
        Ok(Reply {
            status,
            etag,
            location,
            retry_after,
            body,
            challenges,
            closes,
        })
    }
}

/// `NTLM` and `message` as an `Authorization` value.
fn ntlm_header(message: &[u8]) -> Result<Option<HeaderValue>, RemoteError> {
    sensitive(HeaderValue::from_str(&format!(
        "NTLM {}",
        STANDARD.encode(message)
    )))
    .map(Some)
}

/// The header value, marked so that logs leave it out.
fn sensitive(
    value: Result<HeaderValue, ureq::http::header::InvalidHeaderValue>,
) -> Result<HeaderValue, RemoteError> {
    let mut value = value.map_err(|_| {
        RemoteError::new(
            RemoteErrorKind::Rejected,
            "the credential cannot be sent in an HTTP header",
        )
    })?;
    value.set_sensitive(true);
    Ok(value)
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
