//! What the engine needs to sign an account in with OAuth 2.0 and to keep it
//! signed in, independent of the library that speaks HTTP. The host passes an
//! [`Authorizer`]; tests pass a fake one.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_proto::{CustomOAuth, OAuthProvider};

use crate::Interrupt;

mod metadata;

pub use metadata::{
    MetadataUrls, is_https_endpoint, metadata_urls, normalize_issuer, parse_metadata,
};

/// What an access token is for. A token only works with the servers of the
/// resource it was issued for, so one provider can need several.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenPurpose {
    /// Reading and sending mail over IMAP, POP3 and SMTP, or the Gmail API.
    Mail,
    /// Reading and sending mail over Microsoft Graph (`Mail.ReadWrite`,
    /// `Mail.Send`, `MailboxSettings.ReadWrite` and the shared-mailbox
    /// variants). Only Microsoft has it.
    Graph,
    /// The Gmail API as [`Mail`](Self::Mail) has it, and Google Cloud
    /// Pub/Sub (the `pubsub` scope), through which Gmail pushes news. Only
    /// Google has it, and only a Gmail account that names a subscription
    /// asks for the extra permission.
    GmailPubSub,
}

/// An access token and when it stops working.
#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    /// The bearer token to present to the server.
    pub access_token: String,
    /// Seconds since the Unix epoch, UTC, on the engine's [`Clock`](crate::Clock).
    pub expires_at: i64,
}

// The token is a credential: keep it out of logs and panic messages.
impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Token")
            .field("access_token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// What a finished sign-in yields.
#[derive(Clone, PartialEq, Eq)]
pub struct Grant {
    /// The long-lived secret the engine keeps (in [`SecretSlot::OAuthRefresh`](crate::SecretSlot))
    /// to get access tokens with.
    pub refresh_token: String,
    /// The first access token, for the purpose the grant was begun with.
    pub token: Token,
    /// The address of the account that signed in, when the provider told
    /// (from its identity token).
    pub email: Option<String>,
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant")
            .field("refresh_token", &"<redacted>")
            .field("token", &self.token)
            .field("email", &self.email)
            .finish()
    }
}

/// What refreshing an access token yields.
#[derive(Clone, PartialEq, Eq)]
pub struct Refreshed {
    /// The new access token.
    pub token: Token,
    /// The new refresh token when the provider rotated it; the engine must
    /// store it and drop the old one. `None` keeps the old one valid.
    pub refresh_token: Option<String>,
}

impl fmt::Debug for Refreshed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Refreshed")
            .field("token", &self.token)
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Signs accounts in with OAuth 2.0 and refreshes their tokens. Calls block
/// on the network (and, for [`PendingGrant::wait`], on a person).
pub trait Authorizer: Send + Sync {
    /// Starts a sign-in with `provider`: prepares the redirect that brings
    /// the person's answer back and the address to open in a browser.
    /// `login_hint` (an email address) pre-selects the account at the
    /// provider. Fails with [`AuthErrorKind::NotConfigured`] when the app
    /// has no client for `provider`.
    fn begin(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError>;

    /// Trades a refresh token for a new access token. A provider that
    /// refuses the refresh token ([`AuthErrorKind::Denied`]) needs a new
    /// sign-in.
    fn refresh(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        refresh_token: &str,
    ) -> Result<Refreshed, AuthError>;

    /// Starts a sign-in with `provider` through the device authorization
    /// grant (RFC 8628): asks the provider for the code the person enters at
    /// the verification address on another device. Fails with
    /// [`AuthErrorKind::Unsupported`] when the provider has no such grant (an
    /// authorizer that leaves this method out has it for no provider) and
    /// with [`AuthErrorKind::NotConfigured`] when the app has no client for
    /// `provider`.
    fn begin_device(
        &self,
        provider: &OAuthProvider,
        _purpose: TokenPurpose,
    ) -> Result<Box<dyn PendingDevice>, AuthError> {
        Err(AuthError::new(
            AuthErrorKind::Unsupported,
            format!("{provider:?} has no device code sign-in"),
        ))
    }

    /// Tells the provider to invalidate `refresh_token` and every access
    /// token issued from it, so a removed account leaves no live grant
    /// behind (RFC 7009). A provider without a revocation endpoint succeeds
    /// without a request. The engine calls this best effort: a failure is
    /// logged and never stops the account's removal.
    fn revoke(&self, provider: &OAuthProvider, refresh_token: &str) -> Result<(), AuthError>;

    /// Reads the metadata of the authorization server at `issuer` (an
    /// `https` address or a bare host name), as [`metadata_urls`] and
    /// [`parse_metadata`] define it. Fails with
    /// [`AuthErrorKind::Unreachable`] when no document could be fetched, and
    /// with [`AuthErrorKind::Unsupported`] in an authorizer that leaves this
    /// method out.
    fn discover(&self, _issuer: &str) -> Result<CustomOAuth, AuthError> {
        Err(AuthError::new(
            AuthErrorKind::Unsupported,
            "this app cannot look up an OAuth server",
        ))
    }
}

/// A sign-in under way: the person has to open [`url`](Self::url), and the
/// provider then redirects the browser to an address the app catches.
pub trait PendingGrant: Send {
    /// The address to open in a browser.
    fn url(&self) -> &str;

    /// Blocks until the browser is redirected to the app's local listener or
    /// `timeout` passes, then trades the authorization code for tokens. After
    /// a timeout the grant is still pending: `wait` may be called again.
    fn wait(&mut self, timeout: Duration) -> Result<Grant, AuthError>;

    /// Finishes the sign-in from a redirect address the host caught itself
    /// (or the person pasted), as an alternative to [`wait`](Self::wait).
    fn complete(&mut self, redirect_url: &str) -> Result<Grant, AuthError>;

    /// A handle that cancels this sign-in from another thread: a `wait` in
    /// progress, and every later call, fails with [`AuthErrorKind::Denied`].
    fn interrupter(&self) -> Arc<dyn Interrupt>;
}

/// What the person needs to approve a device sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCode {
    /// The short code to enter at [`verification_uri`](Self::verification_uri).
    pub user_code: String,
    /// The address to visit on another device.
    pub verification_uri: String,
    /// Seconds since the Unix epoch, UTC, on the engine's [`Clock`](crate::Clock):
    /// when the code stops working.
    pub expires_at: i64,
    /// How long to wait before the first [`PendingDevice::poll`].
    pub interval: Duration,
}

/// What one [`PendingDevice::poll`] found out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevicePoll {
    /// The person has not approved yet: poll again after `retry_after`.
    Pending { retry_after: Duration },
    /// The person approved.
    Approved(Grant),
}

/// A device sign-in under way. The engine waits as long as each poll asks
/// for, so an implementation only speaks the protocol (the interval, the
/// provider's `slow_down`) and never sleeps.
pub trait PendingDevice: Send {
    /// What to show the person.
    fn code(&self) -> &DeviceCode;

    /// Asks the provider once whether the person approved. A failure ends the
    /// sign-in: [`AuthErrorKind::Denied`] when the person said no or the
    /// code expired.
    fn poll(&mut self) -> Result<DevicePoll, AuthError>;
}

/// Why signing in or refreshing failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct AuthError {
    pub kind: AuthErrorKind,
    /// Detail for logs and error states, in English. Never holds a secret.
    pub message: String,
}

impl AuthError {
    pub fn new(kind: AuthErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// What an [`AuthError`] means for the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthErrorKind {
    /// No access was granted: the person refused or cancelled, or the
    /// provider no longer honours the refresh token (`invalid_grant`).
    /// Only a new sign-in helps.
    Denied,
    /// The browser did not redirect within this wait. The grant is still pending.
    TimedOut,
    /// The provider could not be reached: DNS, TCP, TLS, a timeout or a 5xx
    /// answer. Retrying later may help.
    Unreachable,
    /// Something was malformed: a redirect without a code, a state that does
    /// not match, an answer the provider should not give, a purpose the
    /// provider lacks.
    Invalid,
    /// The app has no OAuth client for this provider, or the provider
    /// rejects the one it has.
    NotConfigured,
    /// The provider does not offer the flow asked for.
    Unsupported,
}
