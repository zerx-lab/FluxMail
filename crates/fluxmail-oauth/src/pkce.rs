//! Random secrets and the PKCE code challenge (RFC 7636).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fluxmail_engine::AuthError;
use sha2::{Digest, Sha256};

use crate::error::invalid;

/// Bytes of entropy in the code verifier (RFC 7636 asks for 32 octets).
const VERIFIER_BYTES: usize = 32;

/// Bytes of entropy in the `state` value.
const STATE_BYTES: usize = 32;

/// A code verifier and its challenge for one authorization request.
pub(crate) struct Pkce {
    /// Sent with the token request; only this client knows it.
    pub(crate) verifier: String,
    /// Sent with the authorization request: `BASE64URL(SHA256(verifier))`.
    pub(crate) challenge: String,
}

impl Pkce {
    pub(crate) fn generate() -> Result<Self, AuthError> {
        let verifier = random_token(VERIFIER_BYTES)?;
        let challenge = challenge_of(&verifier);
        Ok(Self {
            verifier,
            challenge,
        })
    }
}

/// The `S256` challenge of a code verifier.
pub(crate) fn challenge_of(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A fresh value for the `state` parameter.
pub(crate) fn random_state() -> Result<String, AuthError> {
    random_token(STATE_BYTES)
}

/// `bytes` random bytes from the operating system, as URL-safe base64 without
/// padding (only characters RFC 7636 allows in a verifier).
fn random_token(bytes: usize) -> Result<String, AuthError> {
    let mut buffer = vec![0_u8; bytes];
    getrandom::fill(&mut buffer)
        .map_err(|error| invalid(format!("the system has no random number source: {error}")))?;
    Ok(URL_SAFE_NO_PAD.encode(buffer))
}
