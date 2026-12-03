//! JSON batching: up to 20 requests in one HTTP round trip.

use std::collections::HashMap;
use std::time::Duration;

use fluxmail_engine::{RemoteError, parse_retry_after};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use ureq::http::Method;

use crate::http::{Body, Http, IMMUTABLE_IDS, failure, protocol};

/// How many requests Graph accepts in one batch.
pub(crate) const BATCH_LIMIT: usize = 20;

/// One request of a batch.
pub(crate) struct Call {
    method: &'static str,
    /// A path and query under the API root (`/me/messages/{id}`).
    url: String,
    body: Option<Value>,
}

impl Call {
    pub(crate) fn get(url: String) -> Self {
        Self {
            method: "GET",
            url,
            body: None,
        }
    }

    pub(crate) fn post(url: String, body: Option<Value>) -> Self {
        Self {
            method: "POST",
            url,
            body,
        }
    }

    pub(crate) fn patch(url: String, body: Value) -> Self {
        Self {
            method: "PATCH",
            url,
            body: Some(body),
        }
    }

    fn to_json(&self, id: usize) -> Value {
        let id = id.to_string();
        match &self.body {
            Some(body) => json!({
                "id": id, "method": self.method, "url": self.url, "body": body,
                "headers": { "Prefer": IMMUTABLE_IDS, "Content-Type": "application/json" },
            }),
            None => json!({
                "id": id, "method": self.method, "url": self.url,
                "headers": { "Prefer": IMMUTABLE_IDS },
            }),
        }
    }
}

/// What Graph answered to one request of a batch.
pub(crate) struct Answer {
    pub(crate) status: u16,
    retry_after: Option<Duration>,
    body: Option<Value>,
}

impl Answer {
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
        failure(self.status, self.retry_after, self.body.as_ref())
    }

    /// The body as `T`.
    pub(crate) fn json<T: DeserializeOwned>(self) -> Result<T, RemoteError> {
        serde_json::from_value(self.body.unwrap_or(Value::Null))
            .map_err(|error| protocol(format!("Graph answered unexpected JSON: {error}")))
    }
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    responses: Vec<Response>,
}

#[derive(Deserialize)]
struct Response {
    id: String,
    status: u16,
    #[serde(default)]
    headers: HashMap<String, String>,
    body: Option<Value>,
}

impl Http {
    /// Runs `calls` in as few batches as Graph allows, and returns one answer
    /// per call, in order. A refused token, throttling or a failing server
    /// in any answer fails the whole call: the session is of no further use.
    /// Other failures are the answer's to report.
    pub(crate) fn batch(&self, calls: &[Call]) -> Result<Vec<Answer>, RemoteError> {
        let mut answers = Vec::with_capacity(calls.len());
        for chunk in calls.chunks(BATCH_LIMIT) {
            let requests: Vec<Value> = chunk
                .iter()
                .enumerate()
                .map(|(index, call)| call.to_json(index))
                .collect();
            let envelope = json!({ "requests": requests });
            let reply = self
                .send(
                    Method::POST,
                    &self.url("/$batch"),
                    &Body::Json(&envelope),
                    None,
                )?
                .ok()?;
            let Envelope { responses } = reply.json()?;

            let mut slots: Vec<Option<Answer>> = chunk.iter().map(|_| None).collect();
            for response in responses {
                let slot = response
                    .id
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| slots.get_mut(index));
                let Some(slot) = slot else {
                    return Err(protocol(format!(
                        "Graph answered a batch request that was never sent: {}",
                        response.id
                    )));
                };
                *slot = Some(Answer {
                    status: response.status,
                    retry_after: response
                        .headers
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
                        .and_then(|(_, value)| parse_retry_after(value, reply.date())),
                    body: response.body,
                });
            }
            for slot in slots {
                answers
                    .push(slot.ok_or_else(|| protocol("Graph left a batch request unanswered"))?);
            }
        }

        match answers
            .iter()
            .find(|answer| matches!(answer.status, 401 | 429 | 500..=599))
        {
            Some(answer) => Err(answer.error()),
            None => Ok(answers),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_names_its_body_and_opts_in_to_stable_ids() {
        let get = Call::get("/me/messages/m".into()).to_json(3);
        assert_eq!(get["id"], "3");
        assert_eq!(get["method"], "GET");
        assert!(get.get("body").is_none());
        assert_eq!(get["headers"]["Prefer"], IMMUTABLE_IDS);
        assert!(get["headers"].get("Content-Type").is_none());

        let patch = Call::patch("/me/messages/m".into(), json!({"isRead": true})).to_json(0);
        assert_eq!(patch["body"]["isRead"], true);
        assert_eq!(patch["headers"]["Content-Type"], "application/json");
        assert_eq!(patch["headers"]["Prefer"], IMMUTABLE_IDS);
    }
}
