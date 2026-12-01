//! OAuth 2.0 for FluxMail's mail accounts: the engine's
//! [`Authorizer`](fluxmail_engine::Authorizer) for Google, Microsoft and
//! Yahoo.
//!
//! A sign-in is the authorization code flow with PKCE (RFC 7636) and a
//! loopback redirect (RFC 8252 section 7.3): [`begin`](fluxmail_engine::Authorizer::begin)
//! opens a listener on a free port of `127.0.0.1` and returns the address the
//! person opens in a browser; the browser comes back to the listener, whose
//! state check ties the answer to this sign-in; the authorization code is
//! traded for tokens at the provider's token endpoint. Refresh tokens are
//! traded for access tokens the same way.
//!
//! Access tokens are for one purpose ([`TokenPurpose`](fluxmail_engine::TokenPurpose)):
//! Microsoft issues separate ones for IMAP, POP and SMTP and for Graph.

mod authorizer;
mod error;
mod http;
mod id_token;
mod loopback;
mod pkce;
mod provider;
mod redirect;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use authorizer::{ClientConfig, OAuthAuthorizer, OAuthClients};
