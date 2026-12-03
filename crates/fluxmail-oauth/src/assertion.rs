//! Client authentication with a signed JWT (`private_key_jwt`, RFC 7523
//! section 2.2, OpenID Connect Core section 9): the client proves itself with
//! an assertion it signs with a private key whose public half the server holds,
//! so no secret crosses the network.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fluxmail_engine::AuthError;
use p256::ecdsa::SigningKey as EcKey;
use p256::ecdsa::signature::Signer as _;
use p256::pkcs8::DecodePrivateKey as _;
use rsa::{Pkcs1v15Sign, RsaPrivateKey};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::invalid;
use crate::pkce::random_state;

/// The `client_assertion_type` of a JWT signed by the client (RFC 7523
/// section 2.2).
pub(crate) const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// Seconds an assertion is good for. A server accepts one assertion once
/// (`jti`), so it only has to outlive the request and the clocks' difference.
const LIFETIME: i64 = 300;

/// The signing key of a client with its `kid` and the audience its assertions
/// name.
pub(crate) struct ClientKey {
    key: Key,
    id: Option<String>,
    /// The token endpoint of the server (RFC 7523 section 3: a value that
    /// identifies the authorization server, which its token endpoint does).
    audience: String,
}

enum Key {
    /// `RS256`: RSASSA-PKCS1-v1_5 with SHA-256.
    Rsa(Box<RsaPrivateKey>),
    /// `ES256`: ECDSA over P-256 with SHA-256.
    Ec(EcKey),
}

#[derive(Serialize)]
struct Header<'a> {
    alg: &'static str,
    typ: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    kid: Option<&'a str>,
}

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    sub: &'a str,
    aud: &'a str,
    jti: &'a str,
    iat: i64,
    exp: i64,
}

impl ClientKey {
    /// The key in `pem`, a PKCS #8 private key: RSA signs `RS256`, P-256
    /// signs `ES256`. `id` becomes the `kid` of every assertion;
    /// `audience` is what they are addressed to.
    pub(crate) fn parse(
        pem: Option<&str>,
        id: Option<&str>,
        audience: &str,
    ) -> Result<Self, String> {
        let pem = pem
            .map(str::trim)
            .filter(|pem| !pem.is_empty())
            .ok_or("it signs in with a private key but has none")?;
        let key = if let Ok(key) = RsaPrivateKey::from_pkcs8_pem(pem) {
            Key::Rsa(Box::new(key))
        } else if let Ok(key) = EcKey::from_pkcs8_pem(pem) {
            Key::Ec(key)
        } else {
            return Err("the private key is not a PKCS #8 PEM of an RSA or P-256 key".to_owned());
        };
        Ok(Self {
            key,
            id: id
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            audience: audience.to_owned(),
        })
    }

    /// An assertion for `client_id`, valid from `now` (Unix seconds, from the
    /// engine's clock) for a few minutes: a compact JWS with the client as
    /// issuer and subject, a random `jti`, and the server as audience.
    pub(crate) fn assertion(&self, client_id: &str, now: i64) -> Result<String, AuthError> {
        let alg = match self.key {
            Key::Rsa(_) => "RS256",
            Key::Ec(_) => "ES256",
        };
        let header = Header {
            alg,
            typ: "JWT",
            kid: self.id.as_deref(),
        };
        let jti = random_state()?;
        let claims = Claims {
            iss: client_id,
            sub: client_id,
            aud: &self.audience,
            jti: &jti,
            iat: now,
            exp: now.saturating_add(LIFETIME),
        };
        let signing_input = format!("{}.{}", part(&header)?, part(&claims)?);
        let signature = match &self.key {
            Key::Rsa(key) => key
                .sign(
                    Pkcs1v15Sign::new::<Sha256>(),
                    &Sha256::digest(signing_input.as_bytes()),
                )
                .map_err(|error| invalid(format!("cannot sign the client assertion: {error}")))?,
            Key::Ec(key) => {
                let signature: p256::ecdsa::Signature =
                    key.try_sign(signing_input.as_bytes()).map_err(|error| {
                        invalid(format!("cannot sign the client assertion: {error}"))
                    })?;
                // The JWS form is the fixed-size `r || s`, not DER (RFC 7518
                // section 3.4).
                signature.to_bytes().to_vec()
            }
        };
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }
}

/// One JWT segment: `value` as JSON, base64url-encoded.
fn part<T: Serialize>(value: &T) -> Result<String, AuthError> {
    serde_json::to_vec(value)
        .map(|json| URL_SAFE_NO_PAD.encode(json))
        .map_err(|error| invalid(format!("cannot build the client assertion: {error}")))
}
