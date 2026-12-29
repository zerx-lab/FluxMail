//! JMAP request batches and the typed forms of their method responses
//! (RFC 8620 §3 and §5).

use std::collections::HashMap;

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

/// The core capability, always in `using`.
pub(crate) const CORE: &str = "urn:ietf:params:jmap:core";
/// Mail (RFC 8621): mailboxes, emails, threads.
pub(crate) const MAIL: &str = "urn:ietf:params:jmap:mail";
/// Email submission (RFC 8621 §7): identities and sending.
pub(crate) const SUBMISSION: &str = "urn:ietf:params:jmap:submission";
/// Quotas (RFC 9425).
pub(crate) const QUOTA: &str = "urn:ietf:params:jmap:quota";
/// Message disposition notifications, or read receipts (RFC 9007).
pub(crate) const MDN: &str = "urn:ietf:params:jmap:mdn";
/// JMAP over WebSocket (RFC 8887).
pub(crate) const WEBSOCKET: &str = "urn:ietf:params:jmap:websocket";
/// The automatic reply, or vacation response (RFC 8621 §8).
pub(crate) const VACATION: &str = "urn:ietf:params:jmap:vacationresponse";
/// Sieve scripts (RFC 9661).
pub(crate) const SIEVE: &str = "urn:ietf:params:jmap:sieve";
/// Sharing (RFC 9670): principals, and who a mailbox is shared with.
pub(crate) const PRINCIPALS: &str = "urn:ietf:params:jmap:principals";
/// Contacts (RFC 9610): address books and contact cards.
pub(crate) const CONTACTS: &str = "urn:ietf:params:jmap:contacts";

/// A server answer the engine cannot make sense of, or a refused command.
pub(crate) fn protocol(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

/// The server lacks a capability the request needs: a [`RemoteErrorKind::Unsupported`]
/// error.
pub(crate) fn unsupported(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unsupported, message)
}

/// The server was asked to send a message and gave no answer that tells
/// whether it did: a [`RemoteErrorKind::Unreachable`] error, as when the
/// connection breaks. Never a refusal, which would make sending again safe.
pub(crate) fn unsettled(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, message)
}

/// The failure of a step before the request that sends a message. Nothing
/// went out, so a connection that broke there leaves nothing open: the send
/// may simply be tried again later.
pub(crate) fn unsent(mut error: RemoteError) -> RemoteError {
    if error.kind == RemoteErrorKind::Unreachable {
        error.kind = RemoteErrorKind::Deferred;
    }
    error
}

/// What the error type `kind` of a method call (RFC 8620 §3.6.2) or of one
/// object of a `/set` (§5.3) means for the request.
fn error_kind(kind: &str) -> RemoteErrorKind {
    match kind {
        // The server changed nothing, and may take the same call later.
        "serverUnavailable" | "serverFail" => RemoteErrorKind::Deferred,
        // Some of the changes were made, and the server does not say which:
        // as open as after a lost connection.
        "serverPartialFail" => RemoteErrorKind::Unreachable,
        "rateLimit" => RemoteErrorKind::RateLimited,
        "overQuota" => RemoteErrorKind::OverQuota,
        "forbidden" | "accountReadOnly" => RemoteErrorKind::Denied,
        "tooLarge" => RemoteErrorKind::InvalidInput,
        "accountNotFound" => RemoteErrorKind::MailboxUnavailable,
        _ => RemoteErrorKind::Protocol,
    }
}

/// Serde helper: a property the server may send as `null` where the type's
/// default is meant (`created`, `destroyed`, `keywords`, …).
pub(crate) fn nullable<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Names one method call of a [`Batch`], to read its response and to point
/// later calls at its result (RFC 8620 §3.7).
#[derive(Debug, Clone)]
pub(crate) struct CallId {
    id: String,
    method: &'static str,
}

impl CallId {
    /// The call that answers under the same id with another method: the
    /// implicit `Email/set` of `onSuccessUpdateEmail` (RFC 8621 §7.5).
    pub(crate) fn with_method(&self, method: &'static str) -> Self {
        Self {
            id: self.id.clone(),
            method,
        }
    }

    /// The method this call invokes.
    pub(crate) fn method(&self) -> &'static str {
        self.method
    }

    /// A `ResultReference` to `path` of this call's response, for an
    /// argument named with a leading `#`.
    pub(crate) fn reference(&self, path: &str) -> Value {
        json!({ "resultOf": self.id, "name": self.method, "path": path })
    }
}

/// The method calls of one HTTP request.
#[derive(Debug, Default)]
pub(crate) struct Batch {
    calls: Vec<Value>,
    submission: bool,
    quota: bool,
    mdn: bool,
    vacation: bool,
    sieve: bool,
    principals: bool,
    contacts: bool,
}

impl Batch {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// How many calls the batch holds.
    pub(crate) fn len(&self) -> usize {
        self.calls.len()
    }

    /// Adds a call on `account`; `args` is a JSON object without
    /// `accountId`.
    pub(crate) fn call(&mut self, method: &'static str, account: &str, args: Value) -> CallId {
        let id = format!("c{}", self.calls.len());
        let mut args = match args {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        args.insert("accountId".to_owned(), Value::String(account.to_owned()));
        self.submission |= method.starts_with("Identity/") || method.starts_with("EmailSubmission/")
            // The identity an MDN is sent as is a submission object.
            || method == "MDN/send";
        self.quota |= method.starts_with("Quota/");
        self.mdn |= method.starts_with("MDN/");
        self.vacation |= method.starts_with("VacationResponse/");
        self.sieve |= method.starts_with("SieveScript/");
        self.principals |= method.starts_with("Principal/");
        self.contacts |= method.starts_with("AddressBook/") || method.starts_with("ContactCard/");
        self.calls.push(Value::Array(vec![
            Value::String(method.to_owned()),
            Value::Object(args),
            Value::String(id.clone()),
        ]));
        CallId { id, method }
    }

    /// Marks the request as using the sharing capability: a method of
    /// another type that reads or writes `shareWith` (RFC 9670 §2.1).
    pub(crate) fn uses_sharing(&mut self) {
        self.principals = true;
    }

    /// The request body, with the capabilities its methods need.
    pub(crate) fn encode(&self) -> Result<Vec<u8>, RemoteError> {
        let mut using = vec![CORE, MAIL];
        if self.submission {
            using.push(SUBMISSION);
        }
        if self.quota {
            using.push(QUOTA);
        }
        if self.mdn {
            using.push(MDN);
        }
        if self.vacation {
            using.push(VACATION);
        }
        if self.sieve {
            using.push(SIEVE);
        }
        if self.principals {
            using.push(PRINCIPALS);
        }
        if self.contacts {
            using.push(CONTACTS);
        }
        serde_json::to_vec(&json!({ "using": using, "methodCalls": self.calls }))
            .map_err(|error| protocol(format!("cannot encode the JMAP request: {error}")))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReply {
    method_responses: Vec<(String, Box<RawValue>, String)>,
    #[serde(default)]
    session_state: Option<String>,
}

/// The responses of one HTTP request, still in their JSON text.
#[derive(Debug)]
pub(crate) struct Reply {
    responses: Vec<(String, Box<RawValue>, String)>,
    /// The server's session state; differs from the one seen when the
    /// session resource changed.
    pub(crate) session_state: Option<String>,
}

impl Reply {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, RemoteError> {
        let raw: RawReply = serde_json::from_slice(bytes)
            .map_err(|error| protocol(format!("malformed JMAP response: {error}")))?;
        Ok(Self {
            responses: raw.method_responses,
            session_state: raw.session_state,
        })
    }

    /// The typed response of `call`, or why there is none.
    pub(crate) fn get<T: DeserializeOwned>(&self, call: &CallId) -> Result<T, CallError> {
        let Some((name, args, _)) = self
            .responses
            .iter()
            .find(|(name, _, id)| *id == call.id && (name == call.method || name == "error"))
        else {
            return Err(CallError::Missing);
        };
        if name == "error" {
            let error: ErrorBody = serde_json::from_str(args.get())
                .map_err(|error| CallError::Decode(error.to_string()))?;
            return Err(CallError::Method {
                kind: error.kind,
                description: error.description,
            });
        }
        serde_json::from_str(args.get()).map_err(|error| CallError::Decode(error.to_string()))
    }

    /// Like [`get`](Self::get), with any failure as a [`RemoteError`].
    pub(crate) fn require<T: DeserializeOwned>(&self, call: &CallId) -> Result<T, RemoteError> {
        self.get(call)
            .map_err(|error| error.into_remote(call.method))
    }

    /// Like [`require`](Self::require), for a call that sends a message:
    /// without a readable answer it is open whether the message went out.
    pub(crate) fn require_sending<T: DeserializeOwned>(
        &self,
        call: &CallId,
    ) -> Result<T, RemoteError> {
        self.get(call).map_err(|error| {
            let answered = matches!(error, CallError::Method { .. });
            let error = error.into_remote(call.method);
            if answered {
                error
            } else {
                unsettled(error.message)
            }
        })
    }
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    description: Option<String>,
}

/// Why a call has no usable response.
#[derive(Debug)]
pub(crate) enum CallError {
    /// The server answered with a method-level error (RFC 8620 §3.6.2).
    Method {
        kind: String,
        description: Option<String>,
    },
    /// The response has no entry for the call.
    Missing,
    /// The response does not have the shape the method promises.
    Decode(String),
}

impl CallError {
    /// Whether this is the method error `kind` (`cannotCalculateChanges`, …).
    pub(crate) fn is(&self, kind: &str) -> bool {
        matches!(self, Self::Method { kind: actual, .. } if actual == kind)
    }

    pub(crate) fn into_remote(self, method: &str) -> RemoteError {
        match self {
            Self::Method { kind, description } => {
                let message = match description {
                    Some(description) => format!("{method} failed: {kind}: {description}"),
                    None => format!("{method} failed: {kind}"),
                };
                RemoteError::new(error_kind(&kind), message)
            }
            Self::Missing => protocol(format!("the server left {method} unanswered")),
            Self::Decode(error) => protocol(format!("malformed {method} response: {error}")),
        }
    }
}

/// A `/get` response (RFC 8620 §5.1).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GetResult<T> {
    pub(crate) state: String,
    pub(crate) list: Vec<T>,
}

/// An `Email/query` response (RFC 8620 §5.5).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueryResult {
    pub(crate) ids: Vec<String>,
    pub(crate) query_state: String,
    #[serde(default)]
    pub(crate) can_calculate_changes: bool,
    /// Where in the whole result the first of `ids` is.
    #[serde(default)]
    pub(crate) position: Option<u64>,
    /// Set when the server applied a smaller limit than asked for.
    #[serde(default)]
    pub(crate) limit: Option<u64>,
}

impl QueryResult {
    /// Whether nothing follows this page, which was asked for `limit` ids.
    /// A full one may be followed by more, also when it is the server that
    /// capped the limit.
    pub(crate) fn is_last(&self, limit: usize) -> bool {
        let effective = self
            .limit
            .and_then(|cap| usize::try_from(cap).ok())
            .map_or(limit, |cap| cap.min(limit));
        self.ids.is_empty() || self.ids.len() < effective
    }
}

/// A `/changes` response (RFC 8620 §5.2).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChangesResult {
    pub(crate) new_state: String,
    #[serde(default)]
    pub(crate) has_more_changes: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) created: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) updated: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) destroyed: Vec<String>,
}

/// A `/queryChanges` response (RFC 8620 §5.6).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueryChangesResult {
    pub(crate) new_query_state: String,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) removed: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) added: Vec<AddedItem>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AddedItem {
    pub(crate) id: String,
}

/// A `/set` or `Email/import` response (RFC 8620 §5.3).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetResult {
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) created: HashMap<String, Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) updated: HashMap<String, Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) not_created: HashMap<String, SetError>,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) not_updated: HashMap<String, SetError>,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) not_destroyed: HashMap<String, SetError>,
}

impl SetResult {
    /// The server id of the object created under `creation_id`.
    pub(crate) fn created_id(&self, creation_id: &str) -> Option<&str> {
        self.created.get(creation_id)?.get("id")?.as_str()
    }
}

/// Why the server refused to create, update or destroy one object.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetError {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) description: Option<String>,
    /// `alreadyExists` of `Email/import`: the copy already there.
    #[serde(default)]
    pub(crate) existing_id: Option<String>,
}

impl SetError {
    /// `what` said in words: `kind` and the server's description.
    pub(crate) fn describe(&self, what: &str) -> RemoteError {
        let message = match &self.description {
            Some(description) => format!("{what}: {}: {description}", self.kind),
            None => format!("{what}: {}", self.kind),
        };
        RemoteError::new(error_kind(&self.kind), message)
    }
}

/// Splits `items` into requests of calls of at most `per_call` items, with
/// at most `calls_per_request` calls to a request.
pub(crate) fn plan<T>(
    items: Vec<T>,
    per_call: usize,
    calls_per_request: usize,
) -> Vec<Vec<Vec<T>>> {
    let per_call = per_call.max(1);
    let calls_per_request = calls_per_request.max(1);
    let mut requests = Vec::new();
    let mut items = items.into_iter().peekable();
    while items.peek().is_some() {
        let mut calls = Vec::new();
        while calls.len() < calls_per_request && items.peek().is_some() {
            calls.push(items.by_ref().take(per_call).collect());
        }
        requests.push(calls);
    }
    requests
}

/// Escapes a map key for use in a JSON Pointer patch path (RFC 6901).
pub(crate) fn pointer_escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// A JSON array of strings.
pub(crate) fn strings(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(Value::String).collect())
}

/// A JSON object of one entry.
pub(crate) fn single(key: &str, value: impl Into<Value>) -> Value {
    let mut map = Map::new();
    map.insert(key.to_owned(), value.into());
    Value::Object(map)
}
