//! Giving a grant back to the provider (RFC 7009) when an account is removed.

use fluxmail_proto::OAuthClientAuth;

use crate::authorizer::{ClientConfig, add_client};

/// How to revoke a grant at one provider.
pub(crate) struct Revocation {
    /// The revocation endpoint.
    pub(crate) url: String,
    pub(crate) request: Request,
}

/// What a provider's revocation endpoint wants in the request body.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Request {
    /// The refresh token as `token`, nothing else (Google).
    Token,
    /// RFC 7009: the refresh token as `token`, its type, and the client's
    /// credentials (Yahoo, AOL, Fastmail).
    Standard,
    /// An access token as `access_token` with the client's credentials
    /// (Yandex). It revokes the refresh token issued with it, but only a
    /// token issued for a device, so sign-ins name one.
    AccessToken,
}

impl Revocation {
    /// Whether the request names the client, and so has to prove it.
    pub(crate) fn names_client(&self) -> bool {
        self.request != Request::Token
    }

    /// The form to post to revoke `token` for `client`, and the
    /// `Authorization` header value when the client proves itself with HTTP
    /// Basic. `assertion` is the client's signed JWT, when it signs in with
    /// one. For [`Request::AccessToken`], `token` is an access token; for
    /// the other kinds, the refresh token.
    pub(crate) fn form<'a>(
        &self,
        token: &'a str,
        client: &'a ClientConfig,
        auth: OAuthClientAuth,
        assertion: Option<&'a str>,
    ) -> (Vec<(&'a str, &'a str)>, Option<String>) {
        let mut form = Vec::with_capacity(4);
        let mut basic = None;
        match self.request {
            Request::Token => form.push(("token", token)),
            Request::Standard => {
                form.push(("token", token));
                form.push(("token_type_hint", "refresh_token"));
                basic = add_client(&mut form, client, auth, assertion);
            }
            Request::AccessToken => {
                form.push(("access_token", token));
                basic = add_client(&mut form, client, auth, assertion);
            }
        }
        (form, basic)
    }
}
