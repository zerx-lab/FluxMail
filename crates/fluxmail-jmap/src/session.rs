//! The JMAP session resource (RFC 8620 §2): where the API lives, what the
//! server limits, and which capabilities the mail account has.

use std::collections::HashMap;

use fluxmail_engine::{FutureRelease, RemoteError, RemoteErrorKind};
use fluxmail_proto::JmapAccount;
use serde::Deserialize;
use serde_json::Value;
use ureq::http::Uri;

use crate::api::{
    CONTACTS, CORE, MAIL, MDN, PRINCIPALS, QUOTA, SIEVE, SUBMISSION, VACATION, WEBSOCKET, protocol,
    unsupported,
};
use crate::client::GET_CHUNK;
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
    /// `maxObjectsInGet` as the server gives it, before it is fitted to
    /// `maxSizeRequest`: where a server that truncates a `/get` cuts it.
    pub(crate) server_max_get: usize,
    /// `maxObjectsInSet`: changes in one `/set`.
    pub(crate) max_set: usize,
    /// `maxSizeUpload`, when the server says.
    pub(crate) max_upload: Option<u64>,
    /// `maxSizeRequest`: the bytes one API request may have, when the
    /// server says.
    pub(crate) max_request: Option<u64>,
    /// `maxConcurrentRequests`: API requests in flight at once.
    pub(crate) max_concurrent_requests: Option<usize>,
    /// `maxConcurrentUpload`: blob uploads in flight at once.
    pub(crate) max_concurrent_uploads: Option<usize>,
}

/// Bytes an object (an id, an entry of an update) is assumed to take in a
/// request: an id is at most 255 bytes, and an entry's patch is small.
const OBJECT_BYTES: u64 = 512;
/// Bytes a request takes besides its objects: `using`, method names and
/// account ids.
const REQUEST_OVERHEAD: u64 = 2048;

impl Limits {
    /// The objects (ids, entries of an update) a request may carry within
    /// `maxSizeRequest`; `None` when the server does not say.
    fn request_objects(&self) -> Option<usize> {
        self.max_request.map(|max| {
            usize::try_from(max.saturating_sub(REQUEST_OVERHEAD) / OBJECT_BYTES)
                .unwrap_or(usize::MAX)
                .max(1)
        })
    }

    /// These limits with the objects of a call lowered so that one call
    /// stays within `maxSizeRequest`.
    fn fit_to_request_size(mut self) -> Self {
        if let Some(objects) = self.request_objects() {
            self.max_get = self.max_get.min(objects);
            self.max_set = self.max_set.min(objects);
        }
        self
    }

    /// How many calls of a chunked `/get` or `/set` one request carries:
    /// as many as `maxCallsInRequest` lets, and as `maxSizeRequest` leaves
    /// room for. Requests that need several calls to depend on each other
    /// are bound by `max_calls` alone.
    pub(crate) fn chunk_calls(&self) -> usize {
        let Some(objects) = self.request_objects() else {
            return self.max_calls;
        };
        let per_call = self.max_get.min(GET_CHUNK).max(self.max_set);
        self.max_calls.min((objects / per_call).max(1))
    }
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
    /// `notificationMethods`: the URI schemes the `enotify` extension takes;
    /// empty when the server lists none.
    pub(crate) notification_methods: Vec<String>,
    /// The session's `implementation`: the Sieve engine's name and version.
    pub(crate) implementation: Option<String>,
}

/// The session resource, reduced to what a mail session uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Session {
    /// The mail account in use: the primary one, or the one the account
    /// settings name.
    pub(crate) account_id: String,
    /// The account is the signed-in person's own, not one shared with them
    /// (`isPersonal`).
    pub(crate) personal: bool,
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
    /// The account `Principal/get` is asked of: the primary one for
    /// `urn:ietf:params:jmap:principals` (RFC 9670 §2); `None` when the
    /// server does not share mailboxes.
    pub(crate) principals_account: Option<String>,
    /// The account `AddressBook/get` and `ContactCard/get` are asked of
    /// (`urn:ietf:params:jmap:contacts`, RFC 9610); `None` when the server
    /// keeps no contacts.
    pub(crate) contacts_account: Option<String>,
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
    name: String,
    #[serde(default)]
    account_capabilities: HashMap<String, Value>,
    /// The account is the signed-in person's own (RFC 8620 §2).
    #[serde(default)]
    is_personal: Option<bool>,
    #[serde(default)]
    is_read_only: bool,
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
    #[serde(default)]
    max_size_request: Option<u64>,
    #[serde(default)]
    max_concurrent_requests: Option<u64>,
    #[serde(default)]
    max_concurrent_upload: Option<u64>,
}

impl Session {
    /// Fetches the session resource at `url`. The URLs it names are taken
    /// relative to where it was found, after redirects.
    pub(crate) fn fetch(http: &Http, url: &str, wanted: Option<&str>) -> Result<Self, RemoteError> {
        let (bytes, found_at) = http.get_json(url)?;
        let mut session = Self::parse(&bytes, wanted)?;
        // A redirect to another host went without the credential. A URL that
        // names no host would send it there after all.
        let elsewhere = http.authorization().is_some() && host(url) != host(&found_at);
        session.resolve_urls(&found_at, elsewhere)?;
        Ok(session)
    }

    /// Makes the URLs of the resource absolute against `base`, where it was
    /// found. `elsewhere` when the host of `base` may not be borrowed.
    fn resolve_urls(&mut self, base: &str, elsewhere: bool) -> Result<(), RemoteError> {
        // `ws` for `http` and `wss` for `https`.
        let socket_base = base.replacen("http", "ws", 1);
        let urls = [
            Some(&mut self.api_url),
            Some(&mut self.download_url),
            Some(&mut self.upload_url),
            self.event_source_url.as_mut(),
        ]
        .into_iter()
        .flatten()
        .map(|url| (url, base))
        .chain(
            self.web_socket_push
                .as_mut()
                .map(|url| (url, socket_base.as_str())),
        );
        for (url, base) in urls {
            if elsewhere && !names_host(url) {
                return Err(protocol(format!(
                    "the server redirected to another host, whose session names no host in {url}"
                )));
            }
            *url = resolve(base, url);
        }
        Ok(())
    }

    /// The session in `bytes`, for the mail account `wanted` when named,
    /// else for the primary one.
    pub(crate) fn parse(bytes: &[u8], wanted: Option<&str>) -> Result<Self, RemoteError> {
        let doc = read(bytes)?;
        let core: CoreCapability = doc
            .capabilities
            .get(CORE)
            .ok_or_else(|| unsupported("the server does not speak JMAP core"))
            .and_then(|value| {
                CoreCapability::deserialize(value)
                    .map_err(|error| protocol(format!("malformed JMAP core capability: {error}")))
            })?;
        let account_id = choose_account(&doc, wanted)?;
        let account = doc
            .accounts
            .get(&account_id)
            .ok_or_else(|| protocol("the JMAP mail account is not among the accounts"))?;
        if !account.account_capabilities.contains_key(MAIL) {
            return Err(unsupported("the JMAP account has no mail capability"));
        }
        let submission = account.account_capabilities.get(SUBMISSION);
        let principals_account = doc.capabilities.contains_key(PRINCIPALS).then(|| {
            doc.primary_accounts
                .get(PRINCIPALS)
                .cloned()
                .unwrap_or_else(|| account_id.clone())
        });
        // Contacts (RFC 9610): the primary account for them, else the mail
        // account when it has the capability itself.
        let contacts_account = doc.primary_accounts.get(CONTACTS).cloned().or_else(|| {
            account
                .account_capabilities
                .contains_key(CONTACTS)
                .then(|| account_id.clone())
        });
        Ok(Self {
            principals_account,
            contacts_account,
            personal: account.is_personal != Some(false),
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
                    notification_methods: capability
                        .get("notificationMethods")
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
                server_max_get: limit(core.max_objects_in_get, DEFAULT_MAX_OBJECTS),
                max_set: limit(core.max_objects_in_set, DEFAULT_MAX_OBJECTS),
                max_upload: core.max_size_upload,
                max_request: core.max_size_request,
                max_concurrent_requests: core.max_concurrent_requests.map(|n| limit(Some(n), 1)),
                max_concurrent_uploads: core.max_concurrent_upload.map(|n| limit(Some(n), 1)),
            }
            .fit_to_request_size(),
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

fn read(bytes: &[u8]) -> Result<Doc, RemoteError> {
    serde_json::from_slice(bytes)
        .map_err(|error| protocol(format!("malformed JMAP session: {error}")))
}

/// Every mail account the session resource in `bytes` gives access to (RFC
/// 8620 §2), by id. None of them has to be open, or even be the primary one.
pub(crate) fn accounts(bytes: &[u8]) -> Result<Vec<JmapAccount>, RemoteError> {
    let doc = read(bytes)?;
    Ok(mail_accounts(&doc)
        .into_iter()
        .filter_map(|id| {
            let account = doc.accounts.get(id)?;
            Some(JmapAccount {
                id: id.to_owned(),
                name: account.name.clone(),
                is_personal: account.is_personal != Some(false),
                is_read_only: account.is_read_only,
            })
        })
        .collect())
}

/// The ids of the accounts with mail, in order.
fn mail_accounts(doc: &Doc) -> Vec<&str> {
    let mut ids: Vec<&str> = doc
        .accounts
        .iter()
        .filter(|(_, account)| account.account_capabilities.contains_key(MAIL))
        .map(|(id, _)| id.as_str())
        .collect();
    ids.sort_unstable();
    ids
}

/// The mail account to open: `wanted` when named, else the primary one,
/// else the only one, else the only personal one.
fn choose_account(doc: &Doc, wanted: Option<&str>) -> Result<String, RemoteError> {
    if let Some(wanted) = wanted {
        let accounts = mail_accounts(doc);
        return if accounts.contains(&wanted) {
            Ok(wanted.to_owned())
        } else {
            Err(RemoteError::new(
                RemoteErrorKind::MailboxUnavailable,
                format!(
                    "the server has no JMAP mail account {wanted} (mail accounts: {})",
                    accounts.join(", ")
                ),
            ))
        };
    }
    if let Some(id) = doc.primary_accounts.get(MAIL) {
        return Ok(id.clone());
    }
    let accounts = mail_accounts(doc);
    match accounts.as_slice() {
        [] => Err(unsupported("the server offers no JMAP mail account")),
        [only] => Ok((*only).to_owned()),
        several => {
            let own: Vec<&str> = several
                .iter()
                .copied()
                .filter(|id| {
                    doc.accounts
                        .get(*id)
                        .is_none_or(|account| account.is_personal != Some(false))
                })
                .collect();
            match own.as_slice() {
                [personal] => Ok((*personal).to_owned()),
                _ => Err(unsupported(format!(
                    "the server offers several JMAP mail accounts and no primary one: {}",
                    several.join(", ")
                ))),
            }
        }
    }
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

/// The host of `url`, lowercase.
fn host(url: &str) -> Option<String> {
    url.parse::<Uri>().ok()?.host().map(str::to_ascii_lowercase)
}

/// The scheme `reference` starts with, if it has one, and what follows.
fn split_scheme(reference: &str) -> (Option<&str>, &str) {
    match reference.split_once(':') {
        Some((scheme, rest))
            if scheme.starts_with(|first: char| first.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte)) =>
        {
            (Some(scheme), rest)
        }
        _ => (None, reference),
    }
}

/// Whether the URL `reference` names a host of its own.
fn names_host(reference: &str) -> bool {
    split_scheme(reference)
        .1
        .strip_prefix("//")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['/', '?', '#']))
}

/// `reference`, a URL the session resource names, made absolute against
/// `base`, where the resource was found (RFC 3986 §5.2). The text is joined
/// as it is, so the `{variables}` of a template stay. A URL with a scheme and
/// no host, as Cyrus names its WebSocket (`wss:/jmap/ws/`), gets the base's
/// host.
fn resolve(base: &str, reference: &str) -> String {
    let (scheme, rest) = split_scheme(reference);
    let (base_scheme, base_rest) = base.split_once("://").unwrap_or(("https", base));
    if names_host(reference) {
        return match scheme {
            Some(_) => reference.to_owned(),
            None => format!("{base_scheme}:{rest}"),
        };
    }
    let (authority, base_path) =
        base_rest.split_at(base_rest.find(['/', '?', '#']).unwrap_or(base_rest.len()));
    let base_path = base_path.split(['?', '#']).next().unwrap_or_default();
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let path = if rest.starts_with('/') {
        rest.to_owned()
    } else if rest.is_empty() || rest.starts_with(['?', '#']) {
        format!("{base_path}{rest}")
    } else {
        let directory = base_path
            .rsplit_once('/')
            .map_or("", |(directory, _)| directory);
        format!("{directory}/{rest}")
    };
    let scheme = scheme.unwrap_or(base_scheme);
    format!("{scheme}://{authority}{}", without_dot_segments(&path))
}

/// `path`, with its query, without `.` and `..` segments (RFC 3986 §5.2.4).
fn without_dot_segments(path: &str) -> String {
    let (path, query) = path.split_at(path.find(['?', '#']).unwrap_or(path.len()));
    let mut kept: Vec<&str> = Vec::new();
    let mut segments = path.split('/').skip(1).peekable();
    while let Some(segment) = segments.next() {
        if segment != "." && segment != ".." {
            kept.push(segment);
            continue;
        }
        if segment == ".." {
            kept.pop();
        }
        // A last one leaves the slash of its directory.
        if segments.peek().is_none() {
            kept.push("");
        }
    }
    format!("/{}{query}", kept.join("/"))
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
    fn urls_resolve_against_where_the_session_was_found() {
        let base = "https://mail.example.com:8443/.well-known/jmap?x=1";
        for (reference, resolved) in [
            ("/jmap/", "https://mail.example.com:8443/jmap/"),
            (
                "api/{accountId}/",
                "https://mail.example.com:8443/.well-known/api/{accountId}/",
            ),
            (
                "../up/./{accountId}?type={type}",
                "https://mail.example.com:8443/up/{accountId}?type={type}",
            ),
            (
                "//files.example.com/{blobId}",
                "https://files.example.com/{blobId}",
            ),
            (
                "https://files.example.com/{blobId}",
                "https://files.example.com/{blobId}",
            ),
            // Left as it is, for the HTTPS-only client to refuse.
            ("http://plain.example.com/", "http://plain.example.com/"),
            ("wss:/jmap/ws/", "wss://mail.example.com:8443/jmap/ws/"),
            ("wss:///jmap/ws/", "wss://mail.example.com:8443/jmap/ws/"),
        ] {
            assert_eq!(resolve(base, reference), resolved, "{reference}");
        }
    }

    #[test]
    fn a_session_from_another_host_lends_it_to_no_url() {
        let mut session = Session::parse(&doc(json!({})), None).unwrap();
        // URLs that name their host were never taken from the redirect.
        session
            .resolve_urls("https://other.example.com/jmap/session", true)
            .unwrap();
        assert_eq!(session.api_url, "https://x/api");
        "/jmap/api".clone_into(&mut session.api_url);
        let error = session
            .resolve_urls("https://other.example.com/jmap/session", true)
            .unwrap_err();
        assert!(error.message.contains("another host"), "{}", error.message);
    }

    #[test]
    fn limits_and_capabilities_are_read() {
        let session = Session::parse(&doc(json!({})), None).unwrap();
        assert_eq!(session.account_id, "A1");
        assert_eq!(
            session.limits,
            Limits {
                max_calls: 4,
                max_get: 10,
                server_max_get: 10,
                max_set: 20,
                max_upload: Some(1000),
                max_request: None,
                max_concurrent_requests: None,
                max_concurrent_uploads: None,
            }
        );
        assert!(session.personal);
        assert!(!session.submission);
        assert!(!session.quota);
        assert_eq!(session.event_source_url, None);
    }

    #[test]
    fn a_named_account_is_opened_even_when_it_is_shared() {
        let mail = json!({"urn:ietf:params:jmap:mail": {}});
        let bytes = doc(json!({"accounts": {
            "A1": {"isPersonal": true, "accountCapabilities": mail},
            "S1": {"isPersonal": false, "accountCapabilities": mail},
            "N1": {"isPersonal": false, "accountCapabilities": {}}
        }}));
        let primary = Session::parse(&bytes, None).unwrap();
        assert_eq!(primary.account_id, "A1");
        assert!(primary.personal);
        let shared = Session::parse(&bytes, Some("S1")).unwrap();
        assert_eq!(shared.account_id, "S1");
        assert!(!shared.personal);
        for missing in ["N1", "nobody"] {
            let error = Session::parse(&bytes, Some(missing)).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::MailboxUnavailable);
            let message = error.message;
            assert!(message.contains(missing), "{message}");
            assert!(message.contains("A1, S1"), "{message}");
        }
    }

    #[test]
    fn several_mail_accounts_without_a_primary_pick_the_personal_one_or_list_them() {
        let mail = json!({"urn:ietf:params:jmap:mail": {}});
        let account = |own: bool| json!({"isPersonal": own, "accountCapabilities": mail});
        let chosen = doc(json!({
            "primaryAccounts": {},
            "accounts": {"S1": account(false), "A1": account(true)}
        }));
        assert_eq!(Session::parse(&chosen, None).unwrap().account_id, "A1");
        for accounts in [
            json!({"A1": account(true), "A2": account(true)}),
            json!({"S1": account(false), "S2": account(false)}),
        ] {
            let bytes = doc(json!({"primaryAccounts": {}, "accounts": accounts}));
            let error = Session::parse(&bytes, None).unwrap_err();
            assert_eq!(error.kind, fluxmail_engine::RemoteErrorKind::Unsupported);
            let ids: Vec<&str> = accounts
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert!(error.message.contains(&ids.join(", ")), "{}", error.message);
        }
    }

    #[test]
    fn the_request_size_bounds_what_a_request_carries() {
        let capabilities = |size: u64| {
            json!({"capabilities": {
                "urn:ietf:params:jmap:core": {
                    "maxSizeRequest": size,
                    "maxConcurrentRequests": 3,
                    "maxConcurrentUpload": 2,
                    "maxCallsInRequest": 4,
                    "maxObjectsInGet": 10,
                    "maxObjectsInSet": 20
                },
                "urn:ietf:params:jmap:mail": {}
            }})
        };
        // Room for 10 objects over the envelope of a request.
        let small = Session::parse(&doc(capabilities(2048 + 10 * 512)), None).unwrap();
        assert_eq!(small.limits.max_get, 10);
        assert_eq!(small.limits.max_set, 10);
        // The server's own limit stays: some reads need several calls.
        assert_eq!(small.limits.max_calls, 4);
        assert_eq!(small.limits.chunk_calls(), 1);
        assert_eq!(small.limits.max_request, Some(2048 + 10 * 512));
        assert_eq!(small.limits.max_concurrent_requests, Some(3));
        assert_eq!(small.limits.max_concurrent_uploads, Some(2));
        // A generous limit changes nothing.
        let large = Session::parse(&doc(capabilities(10_000_000)), None).unwrap();
        assert_eq!(
            (
                large.limits.max_calls,
                large.limits.max_get,
                large.limits.max_set
            ),
            (4, 10, 20)
        );
    }

    #[test]
    fn missing_limits_fall_back_to_the_rfc_minimums() {
        let bytes = doc(json!({"capabilities": {
            "urn:ietf:params:jmap:core": {},
            "urn:ietf:params:jmap:mail": {}
        }}));
        let session = Session::parse(&bytes, None).unwrap();
        assert_eq!(session.limits.max_calls, 16);
        assert_eq!(session.limits.max_get, 500);
        assert_eq!(session.limits.max_upload, None);
    }

    #[test]
    fn a_lone_mail_account_stands_in_for_a_missing_primary() {
        let bytes = doc(json!({"primaryAccounts": {}}));
        assert_eq!(Session::parse(&bytes, None).unwrap().account_id, "A1");
    }

    #[test]
    fn a_server_without_mail_is_refused() {
        let bytes = doc(json!({
            "primaryAccounts": {},
            "accounts": {"A1": {"accountCapabilities": {}}}
        }));
        assert!(
            Session::parse(&bytes, None)
                .unwrap_err()
                .message
                .contains("no JMAP mail account")
        );
    }

    #[test]
    fn a_session_that_is_not_jmap_is_refused() {
        assert!(Session::parse(b"<html>", None).is_err());
        let bytes = doc(json!({"capabilities": {}}));
        assert!(
            Session::parse(&bytes, None)
                .unwrap_err()
                .message
                .contains("core")
        );
    }

    #[test]
    fn quota_is_found_on_the_account_or_the_server() {
        let account = doc(json!({"accounts": {"A1": {"accountCapabilities": {
            "urn:ietf:params:jmap:mail": {}, "urn:ietf:params:jmap:quota": {}
        }}}}));
        assert!(Session::parse(&account, None).unwrap().quota);
        let server = doc(json!({"capabilities": {
            "urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:quota": {}
        }}));
        assert!(Session::parse(&server, None).unwrap().quota);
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
            let session = Session::parse(
                &doc(json!({
                    "accounts": {"A1": {"accountCapabilities": capability}},
                })),
                None,
            )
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
