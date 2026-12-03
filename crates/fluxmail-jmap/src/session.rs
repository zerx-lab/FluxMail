//! The JMAP session resource (RFC 8620 §2): where the API lives, what the
//! server limits, and which capabilities the mail account has.

use std::collections::HashMap;

use fluxmail_engine::{FutureRelease, RemoteError};
use serde::Deserialize;
use serde_json::Value;

use crate::api::{
    CORE, MAIL, MDN, QUOTA, SIEVE, SUBMISSION, VACATION, WEBSOCKET, protocol, unsupported,
};
use crate::email::parse_date;
use crate::http::Http;

/// The RFC 8620 §2 minimums, for a server that leaves a limit out.
const DEFAULT_MAX_CALLS: usize = 16;
const DEFAULT_MAX_OBJECTS: usize = 500;

/// What the server lets one request do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Limits {
    /// `maxCallsInRequest`.
    pub(crate) max_calls: usize,
    /// `maxObjectsInGet`: ids in one `/get`.
    pub(crate) max_get: usize,
    /// `maxObjectsInSet`: changes in one `/set`.
    pub(crate) max_set: usize,
    /// `maxSizeUpload`, when the server says.
    pub(crate) max_upload: Option<u64>,
}

/// What the account's Sieve capability says (RFC 9661 §1.2.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SieveCapability {
    /// `maxSizeScript`: the largest script the server stores, in octets;
    /// `None` for no limit.
    pub(crate) max_script_size: Option<u64>,
    /// `maxNumberRedirects`: the most `redirect` actions one run may take.
    pub(crate) max_redirects: Option<u32>,
    /// `sieveExtensions`: the Sieve extensions the engine runs.
    pub(crate) extensions: Vec<String>,
    /// The session's `implementation`: the Sieve engine's name and version.
    pub(crate) implementation: Option<String>,
}

/// The session resource, reduced to what a mail session uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Session {
    /// The primary account for mail.
    pub(crate) account_id: String,
    /// Where method calls go.
    pub(crate) api_url: String,
    /// Template with `{accountId}`, `{blobId}`, `{name}`, `{type}`.
    pub(crate) download_url: String,
    /// Template with `{accountId}`.
    pub(crate) upload_url: String,
    /// Template with `{types}`, `{closeafter}`, `{ping}`; the server may
    /// have no push.
    pub(crate) event_source_url: Option<String>,
    /// Changes whenever any of this changes.
    pub(crate) state: String,
    pub(crate) limits: Limits,
    /// The mail account can send (`urn:ietf:params:jmap:submission`).
    pub(crate) submission: bool,
    /// The maximum server-side hold, in seconds (RFC 8621 §1.3.2).
    pub(crate) max_delayed_send: u32,
    /// The SMTP extensions the account's submission capability lists, in
    /// upper case; `None` when the server does not say (RFC 8621 §1.3.2).
    pub(crate) smtp_extensions: Option<Vec<String>>,
    /// How far ahead, and until when, the submission server holds a message
    /// for later release (`FUTURERELEASE`, RFC 4865): the interval in
    /// seconds and the date-time it lists. A server that lists the extension
    /// without them counts as not offering it, as in SMTP: no limit could be
    /// kept.
    pub(crate) future_release: Option<FutureRelease>,
    /// The account has quotas (`urn:ietf:params:jmap:quota`).
    pub(crate) quota: bool,
    /// The account sends and parses read receipts
    /// (`urn:ietf:params:jmap:mdn`, RFC 9007).
    pub(crate) mdn: bool,
    /// The server's JMAP-over-WebSocket endpoint, when it pushes state
    /// changes over it (`urn:ietf:params:jmap:websocket` with
    /// `supportsPush`, RFC 8887).
    pub(crate) web_socket_push: Option<String>,
    /// The account has a vacation response
    /// (`urn:ietf:params:jmap:vacationresponse`, RFC 8621 §8).
    pub(crate) vacation: bool,
    /// The account's Sieve scripts (`urn:ietf:params:jmap:sieve`,
    /// RFC 9661); `None` when it has none.
    pub(crate) sieve: Option<SieveCapability>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Doc {
    #[serde(default)]
    capabilities: HashMap<String, Value>,
    #[serde(default)]
    accounts: HashMap<String, AccountDoc>,
    #[serde(default)]
    primary_accounts: HashMap<String, String>,
    api_url: String,
    download_url: String,
    upload_url: String,
    #[serde(default)]
    event_source_url: Option<String>,
    #[serde(default)]
    state: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountDoc {
    #[serde(default)]
    account_capabilities: HashMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoreCapability {
    #[serde(default)]
    max_size_upload: Option<u64>,
    #[serde(default)]
    max_calls_in_request: Option<u64>,
    #[serde(default)]
    max_objects_in_get: Option<u64>,
    #[serde(default)]
    max_objects_in_set: Option<u64>,
}

impl Session {
    /// Fetches the session resource at `url`.
    pub(crate) fn fetch(http: &Http, url: &str) -> Result<Self, RemoteError> {
        Self::parse(&http.get_json(url)?)
    }

    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, RemoteError> {
        let doc: Doc = serde_json::from_slice(bytes)
            .map_err(|error| protocol(format!("malformed JMAP session: {error}")))?;
        let core: CoreCapability = doc
            .capabilities
            .get(CORE)
            .ok_or_else(|| unsupported("the server does not speak JMAP core"))
            .and_then(|value| {
                CoreCapability::deserialize(value)
                    .map_err(|error| protocol(format!("malformed JMAP core capability: {error}")))
            })?;
        let account_id = match doc.primary_accounts.get(MAIL) {
            Some(id) => id.clone(),
            None => {
                let mut with_mail = doc
                    .accounts
                    .iter()
                    .filter(|(_, account)| account.account_capabilities.contains_key(MAIL))
                    .map(|(id, _)| id.clone());
                match (with_mail.next(), with_mail.next()) {
                    (Some(only), None) => only,
                    _ => return Err(unsupported("the server offers no JMAP mail account")),
                }
            }
        };
        let account = doc
            .accounts
            .get(&account_id)
            .ok_or_else(|| protocol("the JMAP mail account is not among the accounts"))?;
        if !account.account_capabilities.contains_key(MAIL) {
            return Err(unsupported("the JMAP account has no mail capability"));
        }
        let submission = account.account_capabilities.get(SUBMISSION);
        Ok(Self {
            submission: submission.is_some(),
            max_delayed_send: submission
                .and_then(|capability| capability.get("maxDelayedSend"))
                .and_then(Value::as_u64)
                .map_or(0, |seconds| u32::try_from(seconds).unwrap_or(u32::MAX)),
            smtp_extensions: submission
                .and_then(|capability| capability.get("submissionExtensions"))
                .and_then(Value::as_object)
                .map(|extensions| {
                    extensions
                        .keys()
                        .map(|name| name.to_ascii_uppercase())
                        .collect()
                }),
            future_release: submission
                .and_then(|capability| capability.get("submissionExtensions"))
                .and_then(Value::as_object)
                .and_then(|extensions| {
                    extensions
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case("FUTURERELEASE"))
                })
                .and_then(|(_, arguments)| future_release(arguments)),
            quota: account.account_capabilities.contains_key(QUOTA)
                || doc.capabilities.contains_key(QUOTA),
            vacation: account.account_capabilities.contains_key(VACATION)
                || doc.capabilities.contains_key(VACATION),
            sieve: account
                .account_capabilities
                .get(SIEVE)
                .map(|capability| SieveCapability {
                    max_script_size: capability.get("maxSizeScript").and_then(Value::as_u64),
                    max_redirects: capability
                        .get("maxNumberRedirects")
                        .and_then(Value::as_u64)
                        .map(|most| u32::try_from(most).unwrap_or(u32::MAX)),
                    extensions: capability
                        .get("sieveExtensions")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|name| name.as_str().map(str::to_owned))
                        .collect(),
                    implementation: doc
                        .capabilities
                        .get(SIEVE)
                        .and_then(|capability| capability.get("implementation"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                }),
            mdn: account.account_capabilities.contains_key(MDN)
                || doc.capabilities.contains_key(MDN),
            web_socket_push: doc
                .capabilities
                .get(WEBSOCKET)
                .filter(|capability| {
                    capability.get("supportsPush").and_then(Value::as_bool) == Some(true)
                })
                .and_then(|capability| capability.get("url"))
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
                .map(str::to_owned),
            account_id,
            api_url: doc.api_url,
            download_url: doc.download_url,
            upload_url: doc.upload_url,
            event_source_url: doc.event_source_url.filter(|url| !url.is_empty()),
            state: doc.state,
            limits: Limits {
                max_calls: limit(core.max_calls_in_request, DEFAULT_MAX_CALLS),
                max_get: limit(core.max_objects_in_get, DEFAULT_MAX_OBJECTS),
                max_set: limit(core.max_objects_in_set, DEFAULT_MAX_OBJECTS),
                max_upload: core.max_size_upload,
            },
        })
    }
}

/// The arguments of `FUTURERELEASE` as its EHLO line gives them (RFC 4865
/// §3): the longest interval in seconds, then the latest release time as an
/// RFC 3339 date-time.
fn future_release(arguments: &Value) -> Option<FutureRelease> {
    let mut arguments = arguments.as_array()?.iter().filter_map(Value::as_str);
    Some(FutureRelease {
        max_interval: arguments.next()?.parse().ok()?,
        max_until: parse_date(arguments.next()?)?,
    })
}

/// A server limit as a count of at least one.
fn limit(value: Option<u64>, default: usize) -> usize {
    value.map_or(default, |value| {
        usize::try_from(value).unwrap_or(usize::MAX).max(1)
    })
}

/// The session URL for what the person typed: a full URL stays as it is; a
/// bare host, or a URL without a path, is the server's well-known location
/// (RFC 8620 §2.2).
pub(crate) fn session_url(endpoint: &str) -> String {
    let endpoint = endpoint.trim();
    let (scheme, rest) = endpoint.split_once("://").unwrap_or(("https", endpoint));
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if path.is_empty() {
        format!("{scheme}://{host}/.well-known/jmap")
    } else {
        format!("{scheme}://{rest}")
    }
}

/// Expands the level-1 URI template `template` (RFC 6570 simple string
/// expansion, all JMAP needs): each `{name}` becomes the percent-encoded
/// value of the variable of that name, nothing when there is none.
pub(crate) fn expand(template: &str, variables: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 48);
    let mut rest = template;
    while let Some((head, tail)) = rest.split_once('{') {
        out.push_str(head);
        let Some((name, after)) = tail.split_once('}') else {
            out.push('{');
            rest = tail;
            break;
        };
        if let Some((_, value)) = variables.iter().find(|(key, _)| *key == name) {
            push_encoded(&mut out, value);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

fn push_encoded(out: &mut String, value: &str) {
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            for nibble in [byte >> 4, byte & 0x0f] {
                out.push(
                    char::from_digit(u32::from(nibble), 16)
                        .map_or('0', |digit| digit.to_ascii_uppercase()),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn doc(extra: Value) -> Vec<u8> {
        let mut base = json!({
            "capabilities": {
                "urn:ietf:params:jmap:core": {
                    "maxSizeUpload": 1000,
                    "maxCallsInRequest": 4,
                    "maxObjectsInGet": 10,
                    "maxObjectsInSet": 20
                },
                "urn:ietf:params:jmap:mail": {}
            },
            "accounts": {
                "A1": {"accountCapabilities": {"urn:ietf:params:jmap:mail": {}}}
            },
            "primaryAccounts": {"urn:ietf:params:jmap:mail": "A1"},
            "apiUrl": "https://x/api",
            "downloadUrl": "https://x/d/{accountId}/{blobId}/{name}?type={type}",
            "uploadUrl": "https://x/u/{accountId}",
            "state": "s1"
        });
        if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                base.insert(key.clone(), value.clone());
            }
        }
        serde_json::to_vec(&base).unwrap()
    }

    #[test]
    fn limits_and_capabilities_are_read() {
        let session = Session::parse(&doc(json!({}))).unwrap();
        assert_eq!(session.account_id, "A1");
        assert_eq!(
            session.limits,
            Limits {
                max_calls: 4,
                max_get: 10,
                max_set: 20,
                max_upload: Some(1000)
            }
        );
        assert!(!session.submission);
        assert!(!session.quota);
        assert_eq!(session.event_source_url, None);
    }

    #[test]
    fn missing_limits_fall_back_to_the_rfc_minimums() {
        let bytes = doc(json!({"capabilities": {
            "urn:ietf:params:jmap:core": {},
            "urn:ietf:params:jmap:mail": {}
        }}));
        let session = Session::parse(&bytes).unwrap();
        assert_eq!(session.limits.max_calls, 16);
        assert_eq!(session.limits.max_get, 500);
        assert_eq!(session.limits.max_upload, None);
    }

    #[test]
    fn a_lone_mail_account_stands_in_for_a_missing_primary() {
        let bytes = doc(json!({"primaryAccounts": {}}));
        assert_eq!(Session::parse(&bytes).unwrap().account_id, "A1");
    }

    #[test]
    fn a_server_without_mail_is_refused() {
        let bytes = doc(json!({
            "primaryAccounts": {},
            "accounts": {"A1": {"accountCapabilities": {}}}
        }));
        assert!(
            Session::parse(&bytes)
                .unwrap_err()
                .message
                .contains("no JMAP mail account")
        );
    }

    #[test]
    fn a_session_that_is_not_jmap_is_refused() {
        assert!(Session::parse(b"<html>").is_err());
        let bytes = doc(json!({"capabilities": {}}));
        assert!(Session::parse(&bytes).unwrap_err().message.contains("core"));
    }

    #[test]
    fn quota_is_found_on_the_account_or_the_server() {
        let account = doc(json!({"accounts": {"A1": {"accountCapabilities": {
            "urn:ietf:params:jmap:mail": {}, "urn:ietf:params:jmap:quota": {}
        }}}}));
        assert!(Session::parse(&account).unwrap().quota);
        let server = doc(json!({"capabilities": {
            "urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:quota": {}
        }}));
        assert!(Session::parse(&server).unwrap().quota);
    }

    #[test]
    fn urls_are_completed_to_the_well_known_location() {
        assert_eq!(
            session_url("mail.example.com"),
            "https://mail.example.com/.well-known/jmap"
        );
        assert_eq!(
            session_url("https://mail.example.com"),
            "https://mail.example.com/.well-known/jmap"
        );
        assert_eq!(
            session_url("https://mail.example.com/"),
            "https://mail.example.com/.well-known/jmap"
        );
        assert_eq!(
            session_url("https://api.fastmail.com/jmap/session"),
            "https://api.fastmail.com/jmap/session"
        );
        assert_eq!(
            session_url(" http://127.0.0.1:8080 "),
            "http://127.0.0.1:8080/.well-known/jmap"
        );
    }

    #[test]
    fn templates_expand_with_percent_encoding() {
        let url = expand(
            "https://x/d/{accountId}/{blobId}/{name}?type={type}&none={missing}",
            &[
                ("accountId", "A 1"),
                ("blobId", "Gabc/def"),
                ("name", "ünï.txt"),
                ("type", "message/rfc822"),
            ],
        );
        assert_eq!(
            url,
            "https://x/d/A%201/Gabc%2Fdef/%C3%BCn%C3%AF.txt?type=message%2Frfc822&none="
        );
        assert_eq!(expand("a{b", &[]), "a{b");
    }

    #[test]
    fn future_release_is_read_with_its_limits_and_missing_them_is_not_offered() {
        let offered = |extension: Value| {
            let capability = json!({
                "urn:ietf:params:jmap:mail": {},
                "urn:ietf:params:jmap:submission": {
                    "maxDelayedSend": 0,
                    "submissionExtensions": { "FUTURERELEASE": extension },
                },
            });
            let session = Session::parse(&doc(json!({
                "accounts": {"A1": {"accountCapabilities": capability}},
            })))
            .unwrap();
            assert!(
                session
                    .smtp_extensions
                    .as_ref()
                    .is_some_and(|names| names.iter().any(|name| name == "FUTURERELEASE"))
            );
            session.future_release
        };
        assert_eq!(
            offered(json!(["86400", "2030-01-02T03:04:05Z"])),
            Some(FutureRelease {
                max_interval: 86_400,
                max_until: 1_893_553_445,
            })
        );
        // Listed without a limit, or with one that cannot be read: no limit
        // could be kept, so it is not offered.
        for unreadable in [
            json!([]),
            json!(["86400"]),
            json!(["soon", "2030-01-02T03:04:05Z"]),
            json!(["86400", "2030-01-02"]),
            json!(null),
        ] {
            assert_eq!(offered(unreadable.clone()), None, "{unreadable}");
        }
    }
}
