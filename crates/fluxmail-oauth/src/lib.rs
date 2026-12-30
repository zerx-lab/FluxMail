//! OAuth 2.0 for FluxMail's mail accounts: the engine's
//! [`Authorizer`](fluxmail_engine::Authorizer) for Google, Microsoft, Yahoo,
//! AOL, Yandex and Fastmail.
//!
//! A sign-in is the authorization code flow with PKCE (RFC 7636) and a
//! loopback redirect (RFC 8252 section 7.3): [`begin`](fluxmail_engine::Authorizer::begin)
//! opens a listener on a free port of `127.0.0.1` (or `[::1]` on a host
//! without IPv4 loopback) and returns the address the person opens in a
//! browser; the browser comes back to the listener, whose state check ties
//! the answer to this sign-in; the authorization code is traded for tokens
//! at the provider's token endpoint. A registration may instead name a fixed
//! loopback port, or an address the host app catches itself (a private-use
//! scheme or a claimed `https` address, RFC 8252 sections 7.1 and 7.2): then
//! there is no listener and the host hands the redirect to
//! [`complete`](fluxmail_engine::PendingGrant::complete). Refresh tokens are
//! traded for access tokens the same way. A removed account's refresh token
//! is revoked (RFC 7009) at the providers that have an endpoint for it.
//!
//! A custom provider (a server FluxMail has no entry for) without a client id
//! is registered at the server's registration endpoint first (RFC 7591,
//! [`register_client`](fluxmail_engine::Authorizer::register_client)); one
//! whose client signs in with `private_key_jwt` (RFC 7523) proves itself at
//! the token endpoint with an assertion signed by its private key.
//!
//! Microsoft also signs in through the device authorization grant (RFC
//! 8628): [`begin_device`](fluxmail_engine::Authorizer::begin_device).
//!
//! Access tokens are for one purpose ([`TokenPurpose`](fluxmail_engine::TokenPurpose)):
//! Microsoft issues separate ones for IMAP, POP and SMTP and for Graph.
//!
//! A mailbox the person shares between their devices is signed in through
//! FluxMail's own service instead, which keeps the grant for all of them:
//! [`CloudAuthorizer`].

mod assertion;
mod authorizer;
mod cloud;
mod device;
mod error;
mod http;
mod id_token;
mod identity;
mod loopback;
mod page;
mod pkce;
mod provider;
mod redirect;
mod register;
mod revoke;
mod way_back;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use authorizer::{ClientConfig, OAuthAuthorizer, OAuthClients, Redirect};
pub use cloud::{CloudAuthorizer, CloudMailboxes};
