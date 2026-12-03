//! Authorization server metadata: where an issuer publishes it (RFC 8414
//! section 3, OpenID Connect Discovery 1.0 section 4) and how to read it. The
//! functions here only compute and check; the host fetches the documents, so
//! a test answers from memory.

use fluxmail_proto::{CustomOAuth, OAuthClientAuth, OAuthSasl};
use serde::Deserialize;

use super::{AuthError, AuthErrorKind};

/// The scopes discovery asks for when the server lists them: the identity of
/// the person who signed in and, for a refresh token, offline access. The
/// scopes that open the mailbox are the server's own and not in its metadata.
const IDENTITY_SCOPES: [&str; 3] = ["openid", "email", "offline_access"];

/// Where to look for an issuer's metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataUrls {
    /// The issuer identifier the document must name: an `https` address
    /// without query, fragment or trailing slash.
    pub issuer: String,
    /// The documents to try in order: the RFC 8414 one, then OpenID
    /// Connect's.
    pub urls: [String; 2],
}

/// The metadata documents of `issuer`, an `https` address or a bare host
/// name (autoconfig documents name issuers that way).
///
/// RFC 8414 puts the well-known path between the host and the issuer's own
/// path; OpenID Connect appends it to the issuer.
pub fn metadata_urls(issuer: &str) -> Result<MetadataUrls, AuthError> {
    let issuer = normalize_issuer(issuer)?;
    let rest = issuer.strip_prefix("https://").unwrap_or(&issuer);
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, String::new()), |(a, p)| (a, format!("/{p}")));
    let urls = [
        format!("https://{authority}/.well-known/oauth-authorization-server{path}"),
        format!("{issuer}/.well-known/openid-configuration"),
    ];
    Ok(MetadataUrls { issuer, urls })
}

/// `issuer` as an issuer identifier (RFC 8414 section 2): an `https` address
/// with no query, fragment, credentials or trailing slash. A bare host name
/// gets `https://`.
pub fn normalize_issuer(issuer: &str) -> Result<String, AuthError> {
    let issuer = issuer.trim();
    let bad = |reason: &str| {
        AuthError::new(
            AuthErrorKind::Invalid,
            format!("{issuer:?} is not an OAuth issuer: {reason}"),
        )
    };
    let rest = match issuer.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => rest,
        Some(_) => return Err(bad("it must be an https address")),
        None => issuer,
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.starts_with('/') {
        return Err(bad("it names no host"));
    }
    if rest
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '?' | '#' | '@'))
    {
        return Err(bad(
            "it has a query, fragment, credentials or stray characters",
        ));
    }
    Ok(format!("https://{rest}"))
}

/// Whether `url` is an address an OAuth endpoint may have: `https`, with a
/// host, and nothing a request line could not carry.
pub fn is_https_endpoint(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, rest)| {
        scheme.eq_ignore_ascii_case("https")
            && !rest.is_empty()
            && !rest.starts_with('/')
            && !rest.contains('#')
            && !rest.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    })
}

/// The members of a metadata document that matter here (RFC 8414 section 2).
#[derive(Deserialize)]
struct Metadata {
    issuer: Option<String>,
    authorization_endpoint: Option<String>,
    token_endpoint: Option<String>,
    revocation_endpoint: Option<String>,
    device_authorization_endpoint: Option<String>,
    userinfo_endpoint: Option<String>,
    registration_endpoint: Option<String>,
    scopes_supported: Option<Vec<String>>,
    response_types_supported: Option<Vec<String>>,
    grant_types_supported: Option<Vec<String>>,
    code_challenge_methods_supported: Option<Vec<String>>,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

/// What the metadata document `body` of `issuer` (as
/// [`MetadataUrls::issuer`] spells it) says, checked: it names that very
/// issuer (RFC 8414 section 3.3, which stops a server from passing off
/// another's endpoints), every endpoint is `https`, and the server does
/// authorization codes with PKCE `S256` and refresh tokens. Anything it does
/// not say is taken as the RFC's default.
///
/// The client registration is not in the document: `client_id` is empty.
/// The `registration_endpoint` (RFC 7591) is, when the server has one.
pub fn parse_metadata(issuer: &str, body: &[u8]) -> Result<CustomOAuth, AuthError> {
    let invalid = |message: String| AuthError::new(AuthErrorKind::Invalid, message);
    let unsupported = |message: &str| AuthError::new(AuthErrorKind::Unsupported, message);
    let metadata: Metadata = serde_json::from_slice(body)
        .map_err(|error| invalid(format!("the server's metadata is not JSON: {error}")))?;
    match metadata
        .issuer
        .as_deref()
        .map(|named| named.trim_end_matches('/'))
    {
        Some(named) if named == issuer => {}
        Some(named) => {
            return Err(invalid(format!(
                "the metadata of {issuer} names another issuer, {named}"
            )));
        }
        None => return Err(invalid(format!("the metadata of {issuer} names no issuer"))),
    }
    let endpoint = |value: Option<String>, name: &str| -> Result<Option<String>, AuthError> {
        match value.filter(|url| !url.is_empty()) {
            Some(url) if is_https_endpoint(&url) => Ok(Some(url)),
            Some(_) => Err(invalid(format!(
                "the metadata of {issuer} has a {name} that is not an https address"
            ))),
            None => Ok(None),
        }
    };
    let required = |value: Option<String>, name: &str| {
        endpoint(value, name)?
            .ok_or_else(|| invalid(format!("the metadata of {issuer} has no {name}")))
    };
    let authorization_endpoint =
        required(metadata.authorization_endpoint, "authorization_endpoint")?;
    let token_endpoint = required(metadata.token_endpoint, "token_endpoint")?;
    let revocation_endpoint = endpoint(metadata.revocation_endpoint, "revocation_endpoint")?;
    let device_authorization_endpoint = endpoint(
        metadata.device_authorization_endpoint,
        "device_authorization_endpoint",
    )?;
    let userinfo_endpoint = endpoint(metadata.userinfo_endpoint, "userinfo_endpoint")?;
    let registration_endpoint = endpoint(metadata.registration_endpoint, "registration_endpoint")?;

    let lacks = |list: &Option<Vec<String>>, wanted: &str| {
        list.as_ref()
            .is_some_and(|list| !list.iter().any(|item| item == wanted))
    };
    if lacks(&metadata.response_types_supported, "code") {
        return Err(unsupported(
            "the server does not do the authorization code flow",
        ));
    }
    if lacks(&metadata.code_challenge_methods_supported, "S256") {
        return Err(unsupported("the server does not support PKCE with S256"));
    }
    if lacks(&metadata.grant_types_supported, "refresh_token") {
        return Err(unsupported(
            "the server issues no refresh tokens, so an account could not stay signed in",
        ));
    }
    // RFC 8414 section 2: an absent list means `client_secret_basic`.
    let client_auth = match &metadata.token_endpoint_auth_methods_supported {
        Some(methods) if !methods.iter().any(|method| method == "client_secret_basic") => {
            OAuthClientAuth::Post
        }
        _ => OAuthClientAuth::Basic,
    };
    let scopes = metadata
        .scopes_supported
        .map_or_else(Vec::new, |supported| {
            IDENTITY_SCOPES
                .iter()
                .filter(|scope| supported.iter().any(|item| item == *scope))
                .map(|scope| (*scope).to_owned())
                .collect()
        });
    Ok(CustomOAuth {
        issuer: Some(issuer.to_owned()),
        authorization_endpoint,
        token_endpoint,
        revocation_endpoint,
        device_authorization_endpoint,
        userinfo_endpoint,
        client_id: String::new(),
        client_secret: None,
        scopes,
        sasl: OAuthSasl::Auto,
        client_auth,
        registration_endpoint,
        auth_methods_supported: metadata
            .token_endpoint_auth_methods_supported
            .unwrap_or_default(),
        initial_access_token: None,
        private_key: None,
        private_key_id: None,
    })
}

#[cfg(test)]
mod tests;
