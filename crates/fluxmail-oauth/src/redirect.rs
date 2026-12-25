//! Query strings: building the authorization request and reading the answer
//! the provider redirects the browser back with.

use fluxmail_engine::AuthError;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use crate::error::{from_code, invalid};

/// Everything but the RFC 3986 unreserved characters.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Percent-encodes one query component (a space becomes `%20`).
pub(crate) fn encode(text: &str) -> String {
    utf8_percent_encode(text, COMPONENT).to_string()
}

/// `base` with the encoded `params` as its query, after the one it has
/// already (RFC 6749 §3.1 has it retained).
pub(crate) fn with_query(base: &str, params: &[(&str, &str)]) -> String {
    let queried = base.contains('?');
    let mut url = String::with_capacity(base.len() + 256);
    url.push_str(base);
    for (index, (key, value)) in params.iter().enumerate() {
        url.push(if index == 0 && !queried { '?' } else { '&' });
        url.push_str(&encode(key));
        url.push('=');
        url.push_str(&encode(value));
    }
    url
}

/// The query of a redirect address: what follows `?`, up to a `#`.
pub(crate) fn query_of(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once('?')?;
    Some(rest.split_once('#').map_or(rest, |(query, _)| query))
}

/// The decoded `key=value` pairs of a query string (`+` is a space).
pub(crate) fn pairs(query: &str) -> impl Iterator<Item = (String, String)> + '_ {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key), decode(value))
        })
}

fn decode(component: &str) -> String {
    let spaced = component.replace('+', " ");
    percent_decode_str(&spaced).decode_utf8_lossy().into_owned()
}

/// Whether a query is the provider's answer (it carries a `code` or an
/// `error`) and not some other request to the listener.
pub(crate) fn is_answer(query: &str) -> bool {
    pairs(query).any(|(key, _)| key == "code" || key == "error")
}

/// Why a redirect yields no authorization code.
pub(crate) enum NoCode {
    /// It is not the answer to this sign-in, or a mangled copy of it: the
    /// answer may still come.
    Unrelated(AuthError),
    /// The provider refused, which is final.
    Refused(AuthError),
}

/// The authorization code of the provider's redirect, after checking it
/// belongs to the sign-in that expects `expected_state`.
///
/// A redirect carrying another state is refused whatever else it says, so a
/// forged `error=access_denied` cannot end a sign-in either. A provider that
/// leaves the state out of an error answer is believed.
pub(crate) fn authorization_code(query: &str, expected_state: &str) -> Result<String, NoCode> {
    let unrelated = |message: &str| NoCode::Unrelated(invalid(message));
    let mut code = None;
    let mut error = None;
    let mut description = None;
    let mut state = None;
    for (key, value) in pairs(query) {
        match key.as_str() {
            "code" => code = Some(value),
            "error" => error = Some(value),
            "error_description" => description = Some(value),
            "state" => state = Some(value),
            _ => {}
        }
    }
    if let Some(received) = &state
        && received != expected_state
    {
        return Err(unrelated(
            "the redirect's state does not match this sign-in (a forged or stale redirect)",
        ));
    }
    if let Some(error) = error {
        return Err(NoCode::Refused(from_code(&error, description.as_deref())));
    }
    if state.is_none() {
        return Err(unrelated("the redirect carries no state"));
    }
    code.filter(|code| !code.is_empty())
        .ok_or_else(|| unrelated("the redirect carries no authorization code"))
}
