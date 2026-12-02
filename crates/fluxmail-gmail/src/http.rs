//! Bearer-authenticated requests under Gmail's fixed `users/me` resource.

use std::{sync::Arc, time::Duration};

use fluxmail_engine::{Interrupt, RemoteError, RemoteErrorKind};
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

fn transport(error: ureq::Error) -> RemoteError {
    RemoteError::new(
        RemoteErrorKind::Unreachable,
        format!("Gmail request failed: {error}"),
    )
}

struct Stop(Agent);

impl Interrupt for Stop {
    fn interrupt(&self) {
        self.0.clone().shutdown();
    }
}

pub(crate) struct Http {
    agent: Agent,
    api: String,
    authorization: String,
}

impl Http {
    pub(crate) fn new(api: &str, token: &str, https_only: bool) -> Self {
        let config = Agent::config_builder()
            .https_only(https_only)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(120)))
            .build();
        Self {
            agent: Agent::new_with_config(config),
            api: api.into(),
            authorization: format!("Bearer {token}"),
        }
    }

    pub(crate) fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::new(Stop(self.agent.clone()))
    }

    pub(crate) fn close(&self) {
        self.agent.clone().shutdown();
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Response<Body>, RemoteError> {
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.api))
            .header("Authorization", &self.authorization)
            .header("Accept", "application/json");
        let bytes = match body {
            Some(value) => {
                builder = builder.header("Content-Type", "application/json");
                serde_json::to_vec(value).map_err(|error| protocol(error.to_string()))?
            }
            None => Vec::new(),
        };
        let request = builder
            .body(bytes.as_slice())
            .map_err(|error| protocol(error.to_string()))?;
        self.agent.run(request).map_err(transport)
    }

    fn success(mut response: Response<Body>) -> Result<Response<Body>, RemoteError> {
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(32 * 1024)
            .read_to_vec()
            .ok();
        let error = body
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok());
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
        Err(RemoteError::new(
            kind,
            format!("Gmail returned HTTP {status} {reason}"),
        ))
    }

    fn decode<T: DeserializeOwned>(response: Response<Body>) -> Result<T, RemoteError> {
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

    pub(crate) fn post_empty(&self, path: &str, body: &Value) -> Result<(), RemoteError> {
        Self::success(self.request(Method::POST, path, Some(body))?).map(|_| ())
    }

    pub(crate) fn delete(&self, path: &str) -> Result<(), RemoteError> {
        Self::success(self.request(Method::DELETE, path, None)?).map(|_| ())
    }
}
