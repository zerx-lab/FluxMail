//! The address an OpenID Connect identity token names.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fluxmail_engine::{EmailVerification, IdentityClaim, select_identity_claim};
use serde::Deserialize;

use crate::identity::{address, email_verification};

#[derive(Deserialize)]
struct Claims {
    email: Option<String>,
    /// Microsoft's account name, an address for most accounts.
    preferred_username: Option<String>,
    #[serde(default, deserialize_with = "email_verification")]
    email_verified: EmailVerification,
}

/// The address assertion in the token endpoint's response over TLS.
/// This does not validate the token's signature or authenticate an issuer's
/// assertions separately from the endpoint that supplied them.
pub(crate) fn claim(id_token: &str) -> IdentityClaim<String> {
    let Some(payload) = id_token.split('.').nth(1) else {
        return IdentityClaim::Rejected;
    };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')) else {
        return IdentityClaim::Rejected;
    };
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return IdentityClaim::Rejected;
    }
    let Ok(claims) = serde_json::from_slice::<Claims>(&bytes) else {
        return IdentityClaim::Rejected;
    };
    match select_identity_claim(
        claims.email_verified,
        claims.email.as_deref().and_then(address),
        claims.preferred_username.as_deref().and_then(address),
    ) {
        IdentityClaim::Address(email) => IdentityClaim::Address(email.to_owned()),
        IdentityClaim::Lookup => IdentityClaim::Lookup,
        IdentityClaim::Rejected => IdentityClaim::Rejected,
    }
}
