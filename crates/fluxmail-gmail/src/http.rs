//! Bearer-authenticated requests under Gmail's fixed `users/me` resource.

use std::{sync::Arc, time::Duration};

use fluxmail_engine::{Interrupt, RemoteError, RemoteErrorKind, parse_retry_after};
use fluxmail_net::Network;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::{
    Agent, Body,
    http::{Method, Request, Response},
};

const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
const MAX_JSON: u64 = 128 * 1024 * 1024;

pub(crate) fn segment(value: &str) -> String {
    utf8_percent_encode(value, UNRESERVED).to_string()
}

pub(crate) fn protocol(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

/// The account's server cannot do what was asked, however often it is asked.
pub(crate) fn unsupported(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unsupported, message)
}

fn transport(error: ureq::Error) -> RemoteError {
    // A certificate nobody vouches for, with the fingerprint that pins it.
    if let Some(untrusted) = fluxmail_net::http::untrusted_certificate(&error) {
        return RemoteError::new(RemoteErrorKind::UntrustedCertificate, untrusted.to_string());
    }
    RemoteError::new(
        RemoteErrorKind::Unreachable,
        format!("Gmail request failed: {error}"),
    )
}

/// The error an unsuccessful HTTP status means. `reason` is the first
/// reason Google's error body gives. A server worth retrying later (and
/// rate limits, which Google answers with 403 as well as 429) carries the
/// wait the answer asked for, when it did.
pub(crate) fn failure(status: u16, body: &[u8], retry_after: Option<Duration>) -> RemoteError {
    let error = serde_json::from_slice::<Value>(body).ok();
    let reason = error
        .as_ref()
        .and_then(|v| v.pointer("/error/errors/0/reason"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let kind = match status {
        401 => RemoteErrorKind::Rejected,
        408 | 429 | 500..=599 => RemoteErrorKind::Unreachable,
        403 if matches!(
            reason,
            "rateLimitExceeded" | "userRateLimitExceeded" | "dailyLimitExceeded"
        ) =>
        {
            RemoteErrorKind::Unreachable
        }
        _ => RemoteErrorKind::Protocol,
    };
    let message = error
        .as_ref()
        .and_then(|v| v.pointer("/error/message"))
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty());
    let error = RemoteError::new(
        kind,
        match message {
            Some(message) => format!("Gmail returned HTTP {status} {reason}: {message}"),
            None => format!("Gmail returned HTTP {status} {reason}"),
        },
    );
    match retry_after {
        Some(wait) if kind == RemoteErrorKind::Unreachable => error.with_retry_after(wait),
        _ => error,
    }
}

/// The wait the answer's `Retry-After` asks for, counted from the answer's
/// own `Date` when it names a date.
fn retry_after(response: &Response<Body>) -> Option<Duration> {
    let header = |name: &str| response.headers().get(name)?.to_str().ok();
    parse_retry_after(header("retry-after")?, header("date"))
}

struct Stop(Agent);

impl Interrupt for Stop {
    fn interrupt(&self) {
        self.0.clone().shutdown();
    }
}

/// What a server answered, for a caller that treats some failures as
/// answers (a sync token that expired, a contact somebody else changed).
pub(crate) struct Answer {
    pub(crate) status: u16,
    body: Vec<u8>,
    retry_after: Option<Duration>,
}

impl Answer {
    pub(crate) fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The reason Google gives for a failure: the one of an `ErrorInfo`
    /// (`EXPIRED_SYNC_TOKEN`, `ACCESS_TOKEN_SCOPE_INSUFFICIENT`), else the
    /// first of the older `errors` list.
    pub(crate) fn reason(&self) -> Option<String> {
        let error = serde_json::from_slice::<Value>(&self.body).ok()?;
        let info = error
            .pointer("/error/details")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find_map(|detail| detail.get("reason").and_then(Value::as_str));
        info.or_else(|| {
            error
                .pointer("/error/errors/0/reason")
                .and_then(Value::as_str)
        })
        .map(str::to_owned)
    }

    /// The canonical status name of a failure (`FAILED_PRECONDITION`).
    pub(crate) fn status_name(&self) -> Option<String> {
        let error = serde_json::from_slice::<Value>(&self.body).ok()?;
        error
            .pointer("/error/status")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    pub(crate) fn json<T: DeserializeOwned>(&self) -> Result<T, RemoteError> {
        serde_json::from_slice(&self.body)
            .map_err(|error| protocol(format!("invalid Gmail response: {error}")))
    }

    pub(crate) fn error(&self) -> RemoteError {
        failure(self.status, &self.body, self.retry_after)
    }
}

pub(crate) struct Http {
    agent: Agent,
    api: String,
    authorization: String,
}

impl Http {
    /// A client whose connections run through `network`.
    pub(crate) fn new(network: &Network, api: &str, token: &str, https_only: bool) -> Self {
        let config = Agent::config_builder()
            .https_only(https_only)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(120)));
        Self {
            agent: fluxmail_net::http::agent(network, None, config),
            api: api.into(),
            authorization: format!("Bearer {token}"),
        }
    }

    /// A request whose answer is read whatever its status.
    pub(crate) fn exchange(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Answer, RemoteError> {
        let mut response = self.request(method, path, body)?;
        let status = response.status().as_u16();
        let retry_after = retry_after(&response);
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_JSON)
            .read_to_vec()
            .map_err(transport)?;
        Ok(Answer {
            status,
            body,
            retry_after,
        })
    }

    /// The picture at `url`, a public address: no credential goes with the
    /// request. `None` when nothing is there, it is no image or it is longer
    /// than `limit` bytes.
    pub(crate) fn picture(
        &self,
        url: &str,
        limit: u64,
    ) -> Result<Option<(String, Vec<u8>)>, RemoteError> {
        let request = Request::builder()
            .method(Method::GET)
            .uri(url)
            .body(&[][..])
            .map_err(|error| protocol(error.to_string()))?;
        let mut response = self.agent.run(request).map_err(transport)?;
        if !response.status().is_success() {
            return Ok(None);
        }
        let media_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase()
            })
            .filter(|media_type| media_type.starts_with("image/"));
        let Some(media_type) = media_type else {
            return Ok(None);
        };
        match response.body_mut().with_config().limit(limit).read_to_vec() {
            Ok(bytes) => Ok(Some((media_type, bytes))),
            Err(ureq::Error::BodyExceedsLimit(_)) => Ok(None),
            Err(error) => Err(transport(error)),
        }
    }

    pub(crate) fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::new(Stop(self.agent.clone()))
    }

    pub(crate) fn close(&self) {
        self.agent.clone().shutdown();
    }

    pub(crate) fn endpoint(&self, path: &str) -> Result<String, RemoteError> {
        let uri: ureq::http::Uri = self
            .api
            .parse()
            .map_err(|_| protocol("invalid Gmail API URI"))?;
        let scheme = uri
            .scheme_str()
            .ok_or_else(|| protocol("missing Gmail API scheme"))?;
        let host = uri
            .authority()
            .ok_or_else(|| protocol("missing Gmail API host"))?;
        Ok(format!("{scheme}://{host}{path}"))
    }

    pub(crate) fn send_bytes(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        bytes: &[u8],
    ) -> Result<Response<Body>, RemoteError> {
        let request = self.build(method, uri, headers, bytes)?;
        self.agent.run(request).map_err(transport)
    }

    /// Like [`send_bytes`](Self::send_bytes), giving up after `wait`: `None`
    /// when the server had not answered by then. A long poll ends that way.
    pub(crate) fn send_bytes_within(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        bytes: &[u8],
        wait: Duration,
    ) -> Result<Option<Response<Body>>, RemoteError> {
        let request = self.build(method, uri, headers, bytes)?;
        let request = self
            .agent
            .configure_request(request)
            .timeout_global(Some(wait))
            .build();
        match self.agent.run(request) {
            Ok(response) => Ok(Some(response)),
            Err(ureq::Error::Timeout(_)) => Ok(None),
            Err(error) => Err(transport(error)),
        }
    }

    fn build<'a>(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        bytes: &'a [u8],
    ) -> Result<Request<&'a [u8]>, RemoteError> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("Authorization", &self.authorization)
            .header("Accept", "application/json");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder
            .body(bytes)
            .map_err(|error| protocol(error.to_string()))
    }

    /// The API root the session talks to.
    #[cfg(test)]
    pub(crate) fn api(&self) -> &str {
        &self.api
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Response<Body>, RemoteError> {
        let uri = format!("{}{path}", self.api);
        if let Some(body) = body {
            let bytes = serde_json::to_vec(body).map_err(|error| protocol(error.to_string()))?;
            self.send_bytes(
                method,
                &uri,
                &[("Content-Type", "application/json")],
                &bytes,
            )
        } else {
            self.send_bytes(method, &uri, &[], &[])
        }
    }

    pub(crate) fn success(mut response: Response<Body>) -> Result<Response<Body>, RemoteError> {
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let retry_after = retry_after(&response);
        let body = response
            .body_mut()
            .with_config()
            .limit(32 * 1024)
            .read_to_vec()
            .ok();
        Err(failure(
            status,
            body.as_deref().unwrap_or_default(),
            retry_after,
        ))
    }

    pub(crate) fn decode<T: DeserializeOwned>(response: Response<Body>) -> Result<T, RemoteError> {
        let bytes = Self::success(response)?
            .body_mut()
            .with_config()
            .limit(MAX_JSON)
            .read_to_vec()
            .map_err(transport)?;
        serde_json::from_slice(&bytes)
            .map_err(|error| protocol(format!("invalid Gmail response: {error}")))
    }

    pub(crate) fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, RemoteError> {
        Self::decode(self.request(Method::GET, path, None)?)
    }

    pub(crate) fn get_optional<T: DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<Option<T>, RemoteError> {
        let response = self.request(Method::GET, path, None)?;
        if response.status().as_u16() == 404 {
            return Ok(None);
        }
        Self::decode(response).map(Some)
    }

    pub(crate) fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<T, RemoteError> {
        Self::decode(self.request(Method::POST, path, Some(body))?)
    }

    pub(crate) fn patch<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<T, RemoteError> {
        Self::decode(self.request(Method::PATCH, path, Some(body))?)
    }

    pub(crate) fn put<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<T, RemoteError> {
        Self::decode(self.request(Method::PUT, path, Some(body))?)
    }

    pub(crate) fn post_empty(&self, path: &str, body: &Value) -> Result<(), RemoteError> {
        Self::success(self.request(Method::POST, path, Some(body))?).map(|_| ())
    }

    pub(crate) fn delete(&self, path: &str) -> Result<(), RemoteError> {
        Self::success(self.request(Method::DELETE, path, None)?).map(|_| ())
    }

    pub(crate) fn delete_optional(&self, path: &str) -> Result<(), RemoteError> {
        let response = self.request(Method::DELETE, path, None)?;
        if response.status().as_u16() == 404 {
            return Ok(());
        }
        Self::success(response).map(|_| ())
    }
}
