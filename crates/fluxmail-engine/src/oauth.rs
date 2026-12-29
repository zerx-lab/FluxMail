//! What the engine needs to sign an account in with OAuth 2.0 and to keep it
//! signed in, independent of the library that speaks HTTP. The host passes an
//! [`Authorizer`]; tests pass a fake one.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_proto::{CustomOAuth, OAuthClientAuth, OAuthProvider};

use crate::Interrupt;

mod metadata;

pub use metadata::{
    MetadataUrls, is_https_endpoint, metadata_urls, normalize_issuer, parse_metadata,
};

/// How a provider describes its email claim.
#[derive(Default)]
pub enum EmailVerification {
    /// The provider omitted `email_verified`.
    #[default]
    Unspecified,
    Verified,
    Unverified,
    Malformed,
}

/// An address assertion or the decision whether to consult a second source.
pub enum IdentityClaim<T> {
    Address(T),
    Lookup,
    Rejected,
}

/// An explicit denial or malformed verification flag takes precedence over
/// both address fields. Older providers may omit the flag or assert their
/// address through `preferred_username`.
pub fn select_identity_claim<T>(
    verification: EmailVerification,
    email: Option<T>,
    preferred_username: Option<T>,
) -> IdentityClaim<T> {
    match verification {
        EmailVerification::Unverified | EmailVerification::Malformed => IdentityClaim::Rejected,
        EmailVerification::Unspecified | EmailVerification::Verified => match email {
            Some(address) => IdentityClaim::Address(address),
            None => match preferred_username {
                Some(address) => IdentityClaim::Address(address),
                None => IdentityClaim::Lookup,
            },
        },
    }
}

/// The hint names an address only when it matched the provider's list.
/// Otherwise the provider's default, then its first usable list entry, wins.
pub fn select_yandex_identity<T>(
    owned_hint: Option<T>,
    default_email: Option<T>,
    first_listed: Option<T>,
) -> Option<T> {
    match owned_hint {
        Some(address) => Some(address),
        None => match default_email {
            Some(address) => Some(address),
            None => first_listed,
        },
    }
}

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
    /// Reading and writing contacts over Microsoft Graph
    /// (`Contacts.ReadWrite` and the shared-mailbox variant). A token of its
    /// own, so that a grant made before FluxMail asked for contacts, which
    /// Entra refuses a refresh for them, still serves mail. Only Microsoft
    /// has it.
    GraphContacts,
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
    /// The address asserted by the provider's token or identity endpoint.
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

/// What registering a client at a server yields (RFC 7591 section 3.2.1).
#[derive(Clone, PartialEq, Eq)]
pub struct ClientRegistration {
    pub client_id: String,
    /// The secret the server issued; `None` for a public client.
    pub client_secret: Option<String>,
    /// How the client proves itself at the token endpoint: what the server
    /// registered it for.
    pub client_auth: OAuthClientAuth,
    /// Seconds since the Unix epoch, UTC: when the secret stops working;
    /// `None` when it does not expire.
    pub secret_expires_at: Option<i64>,
}

// The secret is a credential: keep it out of logs and panic messages.
impl fmt::Debug for ClientRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientRegistration")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("client_auth", &self.client_auth)
            .field("secret_expires_at", &self.secret_expires_at)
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

    /// The refresh token of a sign-in to `address` that was made elsewhere
    /// and serves this device too, if there is one: the person signed in on
    /// another device and shares it. The engine asks when it has no grant for
    /// the account, or one that is refused, and keeps the answer like a grant
    /// of its own.
    fn held(
        &self,
        _provider: &OAuthProvider,
        _purpose: TokenPurpose,
        _address: &str,
    ) -> Result<Option<String>, AuthError> {
        Ok(None)
    }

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

    /// Registers FluxMail as a client of the server `provider` describes
    /// (RFC 7591, its [`registration_endpoint`](CustomOAuth::registration_endpoint)),
    /// presenting its [`initial_access_token`](CustomOAuth::initial_access_token)
    /// when it has one. The engine calls it for a provider with no client
    /// id, keeps the result and does not register again. Fails with
    /// [`AuthErrorKind::NotConfigured`] when the provider has no
    /// registration endpoint, with [`AuthErrorKind::Invalid`] when the
    /// server refuses the registration or answers nonsense, and with
    /// [`AuthErrorKind::Unsupported`] in an authorizer that leaves this
    /// method out.
    fn register_client(&self, _provider: &CustomOAuth) -> Result<ClientRegistration, AuthError> {
        Err(AuthError::new(
            AuthErrorKind::Unsupported,
            "this app cannot register an OAuth client",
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
    /// (or the person pasted), as an alternative to [`wait`](Self::wait). An
    /// address that is not the answer to this sign-in fails with
    /// [`AuthErrorKind::Invalid`] and leaves it [open](Self::is_open).
    fn complete(&mut self, redirect_url: &str) -> Result<Grant, AuthError>;

    /// Whether [`wait`](Self::wait) or [`complete`](Self::complete) may still
    /// succeed: not once the provider's answer was taken, whatever came of
    /// it, and not after a cancel.
    fn is_open(&self) -> bool;

    /// A handle that cancels this sign-in from another thread: a `wait` in
    /// progress, and every later call, fails with [`AuthErrorKind::Denied`].
    /// Interrupting also frees the port a local listener holds, so that the
    /// next sign-in can listen on it.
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
    /// sign-in: [`AuthErrorKind::Denied`] when the person said no,
    /// [`AuthErrorKind::Expired`] when the code expired.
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
    /// The code of a device sign-in expired before the person approved it.
    /// Another code helps.
    Expired,
    /// The person signed in with another address than the account's.
    WrongAddress,
}
