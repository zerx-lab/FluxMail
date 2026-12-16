//! Which address signed in. Most providers say so in the identity token of
//! the token answer; Yandex and Fastmail send none, and their new access
//! token is traded for the address instead.

use fluxmail_engine::{
    AuthError, EmailVerification, IdentityClaim, select_identity_claim, select_yandex_identity,
};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::error::invalid;
use crate::http::Http;
use crate::id_token;

/// Where a provider tells the address of the account that signed in.
#[derive(Clone)]
pub(crate) enum Identity {
    /// The OpenID Connect identity token of the token answer.
    IdToken,
    /// Yandex ID's user information (`login:email` scope).
    YandexInfo { url: String },
    /// The `username` of the JMAP session resource, which at Fastmail is the
    /// account's address.
    JmapSession { url: String },
    /// OpenID Connect's user information endpoint (Core section 5.3): the
    /// `email` claim, unless the server says it is not verified.
    UserInfo { url: String },
}

impl Identity {
    /// The address the lookup is made at, for the kinds that make one.
    #[cfg(test)]
    pub(crate) fn url_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::IdToken => None,
            Self::YandexInfo { url } | Self::JmapSession { url } | Self::UserInfo { url } => {
                Some(url)
            }
        }
    }
}

#[derive(Deserialize)]
struct YandexInfo {
    default_email: Option<String>,
    #[serde(default)]
    emails: Vec<String>,
}

#[derive(Deserialize)]
struct UserInfo {
    email: Option<String>,
    #[serde(default, deserialize_with = "email_verification")]
    email_verified: EmailVerification,
}

/// `email_verified` is a boolean, though some servers quote it.
/// Serde supplies the default only when the member is absent.
pub(crate) fn email_verification<'de, D>(deserializer: D) -> Result<EmailVerification, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Value::deserialize(deserializer)? {
        Value::Bool(true) => EmailVerification::Verified,
        Value::Bool(false) => EmailVerification::Unverified,
        Value::String(text) if text.trim().eq_ignore_ascii_case("true") => {
            EmailVerification::Verified
        }
        Value::String(text) if text.trim().eq_ignore_ascii_case("false") => {
            EmailVerification::Unverified
        }
        _ => EmailVerification::Malformed,
    })
}

#[derive(Deserialize)]
struct JmapSession {
    username: Option<String>,
}

/// Resolve the identity asserted during either code exchange or device polling.
/// Consult a configured endpoint only if the token response has no assertion.
pub(crate) fn resolve(
    http: &Http,
    identity: &Identity,
    access_token: &str,
    token: Option<&str>,
    hint: Option<&str>,
) -> Result<Option<String>, AuthError> {
    match token.map_or(IdentityClaim::Lookup, id_token::claim) {
        IdentityClaim::Address(email) => Ok(Some(email)),
        IdentityClaim::Rejected => Ok(None),
        IdentityClaim::Lookup => lookup(http, identity, access_token, hint),
    }
}

/// The access token goes only to the configured endpoint.
fn lookup(
    http: &Http,
    identity: &Identity,
    access_token: &str,
    hint: Option<&str>,
) -> Result<Option<String>, AuthError> {
    match identity {
        Identity::IdToken => Ok(None),
        Identity::YandexInfo { url } => {
            let body = http.get(url, &format!("OAuth {access_token}"))?;
            let info: YandexInfo = parse(&body)?;
            let default = info.default_email.as_deref().and_then(address);
            let mut owned = info.emails.iter().filter_map(|email| address(email));
            let first = owned.next();
            let hinted = hint.and_then(|hint| {
                first
                    .filter(|email| email.eq_ignore_ascii_case(hint))
                    .or_else(|| owned.find(|email| email.eq_ignore_ascii_case(hint)))
            });
            Ok(select_yandex_identity(hinted, default, first).map(str::to_owned))
        }
        Identity::UserInfo { url } => {
            let body = http.get(url, &format!("Bearer {access_token}"))?;
            let info: UserInfo = parse(&body)?;
            let claim = select_identity_claim(
                info.email_verified,
                info.email.as_deref().and_then(address),
                None,
            );
            Ok(match claim {
                IdentityClaim::Address(email) => Some(email.to_owned()),
                IdentityClaim::Lookup | IdentityClaim::Rejected => None,
            })
        }
        Identity::JmapSession { url } => {
            let body = http.get(url, &format!("Bearer {access_token}"))?;
            let session: JmapSession = parse(&body)?;
            Ok(session
                .username
                .as_deref()
                .and_then(address)
                .map(str::to_owned))
        }
    }
}

/// Account-address candidates need nonempty text on both sides of `@`.
pub(crate) fn address(text: &str) -> Option<&str> {
    let text = text.trim();
    let (local, domain) = text.split_once('@')?;
    (!local.is_empty() && !domain.is_empty()).then_some(text)
}

fn parse<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, AuthError> {
    if !body.trim_ascii_start().starts_with(b"{") {
        return Err(invalid(
            "the account lookup did not answer with a JSON object",
        ));
    }
    serde_json::from_slice(body)
        .map_err(|error| invalid(format!("the account lookup did not answer JSON: {error}")))
}
