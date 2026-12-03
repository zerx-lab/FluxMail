//! The address an OpenID Connect identity token names.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;

#[derive(Deserialize)]
struct Claims {
    email: Option<String>,
    /// Microsoft's account name, an address for most accounts.
    preferred_username: Option<String>,
}

/// The email address in an identity token's payload.
///
/// The signature is not checked: the token comes straight from the provider's
/// token endpoint over TLS, in answer to a request this client made, and the
/// address is only a hint for the account's login name and display. Nothing
/// is authorized by it.
pub(crate) fn email(id_token: &str) -> Option<String> {
    let payload = id_token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let claims: Claims = serde_json::from_slice(&bytes).ok()?;
    [claims.email, claims.preferred_username]
        .into_iter()
        .flatten()
        .map(|candidate| candidate.trim().to_owned())
        .find(|candidate| is_address(candidate))
}

/// Something with a local part and a domain around one `@`.
pub(crate) fn is_address(text: &str) -> bool {
    text.split_once('@')
        .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty())
}
