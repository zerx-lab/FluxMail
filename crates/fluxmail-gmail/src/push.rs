//! Push through Cloud Pub/Sub, for an account that names a topic and a pull
//! subscription of its own.
//!
//! `users.watch` has Gmail publish a notification to the topic whenever the
//! mailbox changes, for seven days at most. The pull subscription hands the
//! notifications to the session, so that no public endpoint is needed. A
//! notification only says that something changed: the engine finds what with
//! `history.list`.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{Clock, IdleOutcome, RemoteError};
use serde::Deserialize;
use serde_json::json;
use ureq::http::Method;

use crate::http::{Http, protocol, segment};
use crate::same_mailbox;

/// Where Google Cloud Pub/Sub answers.
pub(crate) const PUBSUB_API: &str = "https://pubsub.googleapis.com/v1";

/// How long a watch lasts at the most is Gmail's to say (seven days); Google
/// asks for a new `users.watch` call every day.
const RENEW_EVERY: i64 = 24 * 60 * 60;
/// A watch Gmail ends sooner than a day from now is renewed this long
/// before.
const RENEW_BEFORE_END: i64 = 60 * 60;
/// The longest one pull request is left waiting. Pub/Sub holds a pull that
/// finds no message until one arrives, so this ends the usual quiet poll.
const PULL_WINDOW: Duration = Duration::from_secs(60);
/// The most notifications one pull takes.
const PULL_BATCH: u32 = 100;

pub(crate) struct Push {
    topic: String,
    subscription: String,
    api: String,
    /// The mailbox whose notifications count: a topic can carry those of
    /// several accounts.
    address: String,
    clock: Arc<dyn Clock>,
    /// The time the watch has to be renewed by; `None` until it was made.
    renew_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Millis {
    Text(String),
    Number(i64),
}

#[derive(Deserialize)]
struct Watch {
    /// Milliseconds since the Unix epoch, as a decimal string.
    #[serde(default)]
    expiration: Option<Millis>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pulled {
    #[serde(default)]
    received_messages: Vec<Received>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Received {
    ack_id: String,
    #[serde(default)]
    message: Notice,
}

#[derive(Default, Deserialize)]
struct Notice {
    /// Base64 of `{"emailAddress": …, "historyId": …}`.
    #[serde(default)]
    data: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    email_address: String,
}

impl Notice {
    /// Whether the notice is about `address`. One that cannot be read counts:
    /// a sync that finds nothing costs less than a change gone unseen.
    fn concerns(&self, address: &str) -> bool {
        self.data
            .as_deref()
            .and_then(|data| STANDARD.decode(data).ok())
            .and_then(|bytes| serde_json::from_slice::<Change>(&bytes).ok())
            .is_none_or(|change| same_mailbox(&change.email_address, address))
    }
}

/// `projects/p/subscriptions/s`, each part percent-encoded.
fn resource(name: &str) -> String {
    name.split('/').map(segment).collect::<Vec<_>>().join("/")
}

impl Push {
    pub(crate) fn new(
        topic: &str,
        subscription: &str,
        api: &str,
        address: &str,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            topic: topic.to_owned(),
            subscription: resource(subscription),
            api: api.to_owned(),
            address: address.to_owned(),
            clock,
            renew_at: None,
        }
    }

    /// Waits for a notification of the mailbox: until one arrives, or for
    /// `timeout` (a pull is held for a minute at the most; the caller asks
    /// again).
    pub(crate) fn wait(
        &mut self,
        http: &Http,
        timeout: Duration,
    ) -> Result<IdleOutcome, RemoteError> {
        self.watch(http)?;
        let Some(pulled) = self.pull(http, timeout.min(PULL_WINDOW))? else {
            return Ok(IdleOutcome::TimedOut);
        };
        if pulled.received_messages.is_empty() {
            return Ok(IdleOutcome::TimedOut);
        }
        // Acknowledged first: the notices are hints, and one that fails to
        // be acknowledged is delivered again.
        let ids: Vec<&str> = pulled
            .received_messages
            .iter()
            .map(|received| received.ack_id.as_str())
            .collect();
        self.acknowledge(http, &ids)?;
        let ours = pulled
            .received_messages
            .iter()
            .any(|received| received.message.concerns(&self.address));
        Ok(if ours {
            IdleOutcome::Changed
        } else {
            IdleOutcome::TimedOut
        })
    }

    /// Has Gmail publish to the topic, if it does not yet or the watch is
    /// due for renewal.
    fn watch(&mut self, http: &Http) -> Result<(), RemoteError> {
        let now = self.clock.now();
        if self.renew_at.is_some_and(|due| now < due) {
            return Ok(());
        }
        // No `labelIds`: every change of the mailbox is a notification.
        let started: Watch = http.post("/watch", &json!({ "topicName": self.topic }))?;
        let mut due = now.saturating_add(RENEW_EVERY);
        if let Some(ends) = started.expiration {
            let ends = match ends {
                Millis::Number(millis) => millis,
                Millis::Text(text) => text
                    .parse()
                    .map_err(|_| protocol("Gmail returned an invalid watch expiration"))?,
            };
            due = due.min((ends / 1000).saturating_sub(RENEW_BEFORE_END));
        }
        self.renew_at = Some(due);
        Ok(())
    }

    /// Takes the waiting notifications; `None` when none came within `wait`.
    fn pull(&self, http: &Http, wait: Duration) -> Result<Option<Pulled>, RemoteError> {
        let body = serde_json::to_vec(&json!({ "maxMessages": PULL_BATCH }))
            .map_err(|error| protocol(error.to_string()))?;
        http.send_bytes_within(
            Method::POST,
            &format!("{}/{}:pull", self.api, self.subscription),
            &[("Content-Type", "application/json")],
            &body,
            wait,
        )?
        .map(Http::decode)
        .transpose()
    }

    fn acknowledge(&self, http: &Http, ids: &[&str]) -> Result<(), RemoteError> {
        let body = serde_json::to_vec(&json!({ "ackIds": ids }))
            .map_err(|error| protocol(error.to_string()))?;
        Http::success(http.send_bytes(
            Method::POST,
            &format!("{}/{}:acknowledge", self.api, self.subscription),
            &[("Content-Type", "application/json")],
            &body,
        )?)
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests;
