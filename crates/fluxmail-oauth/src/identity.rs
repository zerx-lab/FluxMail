//! Which address signed in. Most providers say so in the identity token of
//! the token answer; Yandex and Fastmail send none, and their new access
//! token is traded for the address instead.

use fluxmail_engine::AuthError;
use serde::Deserialize;

use crate::error::invalid;
use crate::http::Http;
use crate::id_token::is_address;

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
    email_verified: Option<Verified>,
}

/// `email_verified` is a boolean, though some servers quote it.
#[derive(Deserialize)]
#[serde(untagged)]
enum Verified {
    Flag(bool),
    Text(String),
}

impl Verified {
    fn is_false(&self) -> bool {
        match self {
            Self::Flag(flag) => !flag,
            Self::Text(text) => text.trim().eq_ignore_ascii_case("false"),
        }
    }
}

#[derive(Deserialize)]
struct JmapSession {
    username: Option<String>,
}

/// The address of the account `access_token` belongs to, for a provider whose
/// token answer names none. `hint` is the address the person said they sign
/// in with: Yandex accounts own several (`yandex.ru`, `yandex.com`, `ya.ru`,
/// ...), and the one the person means is the answer when the account owns it.
/// The default address is the answer otherwise.
///
/// The token goes only to the address the registry names, never to one the
/// provider's answers give.
pub(crate) fn lookup(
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
            let owned: Vec<&str> = info
                .emails
                .iter()
                .map(|address| address.trim())
                .filter(|address| is_address(address))
                .collect();
            let default = info
                .default_email
                .as_deref()
                .map(str::trim)
                .filter(|address| is_address(address));
            let hinted = hint.and_then(|hint| {
                owned
                    .iter()
                    .copied()
                    .find(|address| address.eq_ignore_ascii_case(hint))
            });
            Ok(hinted
                .or(default)
                .or_else(|| owned.first().copied())
                .map(str::to_owned))
        }
        Identity::UserInfo { url } => {
            let body = http.get(url, &format!("Bearer {access_token}"))?;
            let info: UserInfo = parse(&body)?;
            Ok(info
                .email
                .map(|email| email.trim().to_owned())
                .filter(|email| is_address(email))
                .filter(|_| {
                    !info
                        .email_verified
                        .is_some_and(|verified| verified.is_false())
                }))
        }
        Identity::JmapSession { url } => {
            let body = http.get(url, &format!("Bearer {access_token}"))?;
            let session: JmapSession = parse(&body)?;
            Ok(session
                .username
                .map(|username| username.trim().to_owned())
                .filter(|username| is_address(username)))
        }
    }
}

fn parse<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, AuthError> {
    serde_json::from_slice(body)
        .map_err(|error| invalid(format!("the account lookup did not answer JSON: {error}")))
}
