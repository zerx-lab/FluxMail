//! OAuth grants, browser callbacks and per-resource access tokens.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak, mpsc};
use std::thread;
use std::time::Duration;

use fluxmail_proto::{
    AccountId, Auth, CustomOAuth, Event, OAuthClientAuth, OAuthProvider, ServerSettings,
};
use serde::{Deserialize, Serialize};

use super::Engine;
use crate::shared::Shared;
use crate::{
    AuthError, AuthErrorKind, ClientRegistration, DevicePoll, Error, Grant, Interrupt,
    PendingDevice, PendingGrant, SecretSlot, Token, TokenPurpose,
};

const BROWSER_TIMEOUT: Duration = Duration::from_secs(300);
const CALLBACK_INTERVAL: Duration = Duration::from_millis(100);
const EXPIRY_MARGIN: i64 = 30;
/// What a grant of a [`OAuthProvider::Custom`] provider is named in the secret
/// store, where the built-in providers have their snake_case name.
const CUSTOM_GRANT: &str = "custom";

/// The client a custom provider registered at its server (RFC 7591) for an
/// account, as the secret store keeps it: enough to sign in again without
/// registering anew, and to tell whether it is still the server's client.
#[derive(Serialize, Deserialize)]
struct StoredClient {
    issuer: Option<String>,
    token_endpoint: String,
    client_id: String,
    client_secret: Option<String>,
    client_auth: OAuthClientAuth,
    /// When the secret expires, if it does.
    expires_at: Option<i64>,
}

impl StoredClient {
    fn new(custom: &CustomOAuth, registration: ClientRegistration) -> Self {
        Self {
            issuer: custom.issuer.clone(),
            token_endpoint: custom.token_endpoint.clone(),
            client_id: registration.client_id,
            client_secret: registration.client_secret,
            client_auth: registration.client_auth,
            expires_at: registration.secret_expires_at,
        }
    }

    /// Whether the client was registered at the server `custom` names.
    fn is_at(&self, custom: &CustomOAuth) -> bool {
        self.issuer == custom.issuer && self.token_endpoint == custom.token_endpoint
    }

    fn expired(&self, now: i64) -> bool {
        self.expires_at.is_some_and(|expires_at| expires_at <= now)
    }
}

#[derive(Default)]
pub(crate) struct OAuthState {
    pending: Mutex<HashMap<AccountId, Arc<Attempt>>>,
    tokens: Mutex<HashMap<AccountId, Arc<Mutex<AccessTokens>>>>,
}

#[derive(Default)]
struct AccessTokens {
    /// The token of each resource, with the provider (without a client
    /// secret) it was issued by, so a token never outlives a change of
    /// provider.
    tokens: HashMap<TokenPurpose, (OAuthProvider, Token)>,
}

struct Attempt {
    /// Where [`Command::CompleteAuthorization`](fluxmail_proto::Command::CompleteAuthorization)
    /// sends the redirect; only a browser sign-in takes one.
    manual: Option<mpsc::Sender<Callback>>,
    stop: Arc<dyn Interrupt>,
}

/// A sign-in its authorizer has begun, before the engine's thread runs it.
enum Flow {
    Browser(Box<dyn PendingGrant>),
    Device(Box<dyn PendingDevice>),
}

/// What a sign-in's thread waits on.
enum Waiting {
    Browser(Box<dyn PendingGrant>, mpsc::Receiver<Callback>),
    Device(Box<dyn PendingDevice>, Arc<DeviceStop>),
}

impl Waiting {
    /// Blocks until the sign-in ends; a browser sign-in finished by
    /// [`Command::CompleteAuthorization`](fluxmail_proto::Command::CompleteAuthorization)
    /// also names whom to answer.
    fn run(self) -> (Result<Grant, AuthError>, Option<CallbackReply>) {
        match self {
            Self::Browser(grant, incoming) => await_browser(grant, &incoming),
            Self::Device(device, stop) => (await_device(device, &stop), None),
        }
    }
}

/// Ends a device sign-in's polling and wakes its thread out of the pause
/// between two polls.
#[derive(Default)]
struct DeviceStop {
    stopped: Mutex<bool>,
    woken: Condvar,
}

impl Interrupt for DeviceStop {
    fn interrupt(&self) {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.woken.notify_all();
    }
}

impl DeviceStop {
    /// Waits up to `pause` for the stop; `true` when it came.
    fn sleep(&self, pause: Duration) -> bool {
        let stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        let (stopped, _timeout) = self
            .woken
            .wait_timeout_while(stopped, pause, |stopped| !*stopped)
            .unwrap_or_else(PoisonError::into_inner);
        *stopped
    }
}

type CallbackReply = mpsc::Sender<Result<(), Error>>;

struct Callback {
    url: String,
    reply: CallbackReply,
}

impl OAuthState {
    /// Serializes rotating refresh tokens across all resources of an account.
    fn tokens(&self, account: AccountId) -> Result<Arc<Mutex<AccessTokens>>, Error> {
        let mut tokens = self.tokens.lock().map_err(|_| Error::Poisoned)?;
        Ok(Arc::clone(tokens.entry(account).or_default()))
    }

    /// Stops pending browser callbacks when the engine closes.
    pub(crate) fn cancel_pending(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            for (_, attempt) in pending.drain() {
                attempt.stop.interrupt();
            }
        }
    }
}

impl Engine {
    /// [`Command::Authorize`](fluxmail_proto::Command::Authorize).
    pub(super) fn authorize(
        &self,
        account: AccountId,
        provider: OAuthProvider,
    ) -> Result<(), Error> {
        let (address, purpose) = self.sign_in_target(account, &provider)?;
        let (provider, begin) = match self.with_client(account, provider.clone()) {
            Ok(registered) => {
                let begin = self
                    .shared
                    .authorizer
                    .begin(&registered, purpose, Some(address.as_str()))
                    .map(Flow::Browser)
                    .map_err(Error::from);
                (registered, begin)
            }
            Err(error) => (provider, Err(error)),
        };
        self.sign_in(account, provider, purpose, begin)
    }

    /// [`Command::AuthorizeWithDeviceCode`](fluxmail_proto::Command::AuthorizeWithDeviceCode).
    pub(super) fn authorize_with_device_code(
        &self,
        account: AccountId,
        provider: OAuthProvider,
    ) -> Result<(), Error> {
        let (_, purpose) = self.sign_in_target(account, &provider)?;
        let (provider, begin) = match self.with_client(account, provider.clone()) {
            Ok(registered) => {
                let begin = self
                    .shared
                    .authorizer
                    .begin_device(&registered, purpose)
                    .map(Flow::Device)
                    .map_err(Error::from);
                (registered, begin)
            }
            Err(error) => (provider, Err(error)),
        };
        self.sign_in(account, provider, purpose, begin)
    }

    /// [`Query::DiscoverOAuth`](fluxmail_proto::Query::DiscoverOAuth).
    pub(super) fn discover_oauth(&self, issuer: &str) -> Result<CustomOAuth, Error> {
        Ok(self.shared.authorizer.discover(issuer)?)
    }

    /// The provider to sign `account` in with. A custom provider that has no
    /// client id gets the client registered for the account before, or, when
    /// the server has a registration endpoint (RFC 7591), a new one: kept in
    /// the secret store, remembered in the account's settings and reused from
    /// then on. A client the secret store knows by its id gets its secret
    /// back, as the settings do not keep one. Whatever the sign-in does not
    /// need again (the registration's access token) is dropped.
    fn with_client(
        &self,
        account: AccountId,
        provider: OAuthProvider,
    ) -> Result<OAuthProvider, Error> {
        let OAuthProvider::Custom(mut custom) = provider else {
            return Ok(provider);
        };
        // A client that proves itself with a key of its own is registered by
        // the person: dynamic registration cannot tell the server the key.
        if custom.client_auth != OAuthClientAuth::PrivateKeyJwt {
            // Serialized with refreshes and other sign-ins of the account, so
            // that two sign-ins do not register two clients.
            let tokens = self.shared.oauth_state.tokens(account)?;
            let _serial = tokens.lock().map_err(|_| Error::Poisoned)?;
            self.use_registered_client(account, &mut custom)?;
        }
        custom.initial_access_token = None;
        Ok(OAuthProvider::Custom(custom))
    }

    fn use_registered_client(
        &self,
        account: AccountId,
        custom: &mut CustomOAuth,
    ) -> Result<(), Error> {
        let slot = SecretSlot::OAuthClient(account);
        let now = self.shared.clock.now();
        let stored = self
            .shared
            .secrets
            .get(slot)?
            .and_then(|stored| serde_json::from_str::<StoredClient>(&stored).ok())
            .filter(|stored| stored.is_at(custom));
        let named = |stored: &StoredClient| stored.client_id == custom.client_id;
        match stored {
            // A registration of an earlier sign-in, still good.
            Some(stored)
                if !stored.expired(now) && (custom.client_id.is_empty() || named(&stored)) =>
            {
                if custom.client_id.is_empty() || custom.client_secret.is_none() {
                    custom.client_secret = stored.client_secret;
                    custom.client_auth = stored.client_auth;
                }
                custom.client_id = stored.client_id;
                return Ok(());
            }
            // A client the person registered by hand, not the engine.
            Some(stored) if !custom.client_id.is_empty() && !named(&stored) => return Ok(()),
            None if !custom.client_id.is_empty() => return Ok(()),
            // No client yet, or the registered one's secret has expired:
            // register anew.
            _ => {}
        }
        if custom.registration_endpoint.is_none() {
            return Ok(());
        }
        let stale = custom.client_id.clone();
        let registration = self.shared.authorizer.register_client(custom)?;
        let stored = StoredClient::new(custom, registration);
        let kept = serde_json::to_string(&stored).map_err(|error| {
            AuthError::new(
                AuthErrorKind::Invalid,
                format!("cannot keep the registered client: {error}"),
            )
        })?;
        self.shared.secrets.set(slot, &kept)?;
        custom.client_id = stored.client_id;
        custom.client_secret = stored.client_secret;
        custom.client_auth = stored.client_auth;
        self.remember_client(account, custom, &stale)
    }

    /// Writes the registered client's id and authentication method into the
    /// settings of `account` when they name the same custom provider without
    /// a client (or with the `stale` one), so a later sign-in names it. The
    /// secret stays in the secret store.
    fn remember_client(
        &self,
        account: AccountId,
        registered: &CustomOAuth,
        stale: &str,
    ) -> Result<(), Error> {
        let Some(mut settings) = self
            .shared
            .lock()?
            .account(account)?
            .and_then(|row| row.settings)
        else {
            return Ok(());
        };
        let auth = match &mut settings {
            ServerSettings::Imap(imap) => &mut imap.auth,
            ServerSettings::Pop3(pop3) => &mut pop3.auth,
            ServerSettings::Jmap(jmap) => &mut jmap.auth,
            ServerSettings::Graph(_) | ServerSettings::Gmail(_) => return Ok(()),
        };
        let Auth::OAuth2(OAuthProvider::Custom(configured)) = auth else {
            return Ok(());
        };
        if configured.client_id != stale
            || configured.issuer != registered.issuer
            || configured.token_endpoint != registered.token_endpoint
        {
            return Ok(());
        }
        configured.client_id.clone_from(&registered.client_id);
        configured.client_auth = registered.client_auth;
        self.store_settings(account, &settings)?;
        Ok(())
    }

    /// The account's address and what its new access tokens are for.
    fn sign_in_target(
        &self,
        account: AccountId,
        provider: &OAuthProvider,
    ) -> Result<(String, TokenPurpose), Error> {
        let row = self
            .shared
            .lock()?
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        let purpose = match (provider, row.settings.as_ref()) {
            (OAuthProvider::Microsoft, None | Some(ServerSettings::Graph(_))) => {
                TokenPurpose::Graph
            }
            // The permission to pull the subscription is asked for with the
            // sign-in, and only by an account that names one.
            (OAuthProvider::Google, Some(ServerSettings::Gmail(gmail)))
                if gmail.pubsub.is_some() =>
            {
                TokenPurpose::GmailPubSub
            }
            _ => TokenPurpose::Mail,
        };
        Ok((row.address.as_str().to_owned(), purpose))
    }

    /// Runs a sign-in `begin` started (without the storage lock, as it may
    /// reach the network) on a thread of its own, and announces it. The
    /// result is an event either way.
    fn sign_in(
        &self,
        account: AccountId,
        provider: OAuthProvider,
        purpose: TokenPurpose,
        begin: Result<Flow, Error>,
    ) -> Result<(), Error> {
        let tokens = self.shared.oauth_state.tokens(account)?;
        let _serial = tokens.lock().map_err(|_| Error::Poisoned)?;
        let mut pending = self
            .shared
            .oauth_state
            .pending
            .lock()
            .map_err(|_| Error::Poisoned)?;
        let storage = self.shared.lock()?;
        if storage.account(account)?.is_none() {
            return Err(Error::AccountNotFound(account));
        }
        let flow = match begin {
            Ok(flow) => flow,
            Err(error) => {
                return authorization_result(&storage, account, &provider, Err(error));
            }
        };
        let (announcement, attempt, waiting) = start(flow, account, &provider);
        let shared = Arc::downgrade(&self.shared);
        let worker_attempt = Arc::clone(&attempt);
        let worker_provider = provider.clone();
        let spawned = thread::Builder::new()
            .name(format!("fluxmail-authorize-{account}"))
            .spawn(move || {
                let _scope = shared.upgrade().map(|shared| shared.network.enter(account));
                let (result, reply) = waiting.run();
                let result = finish(
                    &shared,
                    account,
                    &worker_provider,
                    purpose,
                    &worker_attempt,
                    result,
                );
                if let Some(reply) = reply {
                    reply.send(result).ok();
                }
            });
        if let Err(error) = spawned {
            let error = AuthError::new(
                AuthErrorKind::Unreachable,
                format!("cannot start sign-in: {error}"),
            );
            return authorization_result(&storage, account, &provider, Err(error.into()));
        }
        if let Some(previous) = pending.insert(account, attempt) {
            previous.stop.interrupt();
        }
        storage.publish(announcement);
        Ok(())
    }

    /// [`Command::CompleteAuthorization`](fluxmail_proto::Command::CompleteAuthorization).
    pub(super) fn complete_authorization(
        &self,
        account: AccountId,
        redirect_url: String,
    ) -> Result<(), Error> {
        let (reply, result) = mpsc::channel();
        {
            let pending = self
                .shared
                .oauth_state
                .pending
                .lock()
                .map_err(|_| Error::Poisoned)?;
            let attempt = pending.get(&account).ok_or_else(|| no_attempt(account))?;
            let manual = attempt.manual.as_ref().ok_or_else(|| {
                AuthError::new(
                    AuthErrorKind::Invalid,
                    format!("account {account} is signing in with a device code, not a redirect"),
                )
            })?;
            manual
                .send(Callback {
                    url: redirect_url,
                    reply,
                })
                .map_err(|_| no_attempt(account))?;
        }
        result.recv().map_err(|_| no_attempt(account))?
    }
}

/// What the client is told about `flow`, the record of it, and what its
/// thread waits on.
fn start(
    flow: Flow,
    account: AccountId,
    provider: &OAuthProvider,
) -> (Event, Arc<Attempt>, Waiting) {
    match flow {
        Flow::Browser(grant) => {
            let announcement = Event::AuthorizationRequested {
                account,
                provider: provider.without_secret().into_owned(),
                url: grant.url().to_owned(),
            };
            let (manual, incoming) = mpsc::channel();
            let attempt = Arc::new(Attempt {
                manual: Some(manual),
                stop: grant.interrupter(),
            });
            (announcement, attempt, Waiting::Browser(grant, incoming))
        }
        Flow::Device(device) => {
            let code = device.code();
            let announcement = Event::DeviceCodeIssued {
                account,
                provider: provider.without_secret().into_owned(),
                user_code: code.user_code.clone(),
                verification_uri: code.verification_uri.clone(),
                expires_at: code.expires_at,
            };
            let stop = Arc::new(DeviceStop::default());
            let attempt = Arc::new(Attempt {
                manual: None,
                stop: Arc::<DeviceStop>::clone(&stop),
            });
            (announcement, attempt, Waiting::Device(device, stop))
        }
    }
}

fn await_browser(
    mut grant: Box<dyn PendingGrant>,
    incoming: &mpsc::Receiver<Callback>,
) -> (Result<Grant, AuthError>, Option<CallbackReply>) {
    let mut remaining = BROWSER_TIMEOUT;
    loop {
        if let Ok(callback) = incoming.try_recv() {
            return (grant.complete(&callback.url), Some(callback.reply));
        }
        let interval = remaining.min(CALLBACK_INTERVAL);
        let result = grant.wait(interval);
        remaining -= interval;
        if remaining.is_zero()
            || !matches!(&result, Err(error) if error.kind == AuthErrorKind::TimedOut)
        {
            return (result, None);
        }
    }
}

/// Polls as the provider asks until the person approves, the code expires
/// (the poll fails) or `stop` comes.
fn await_device(mut device: Box<dyn PendingDevice>, stop: &DeviceStop) -> Result<Grant, AuthError> {
    let mut pause = device.code().interval;
    loop {
        if stop.sleep(pause) {
            return Err(AuthError::new(
                AuthErrorKind::Denied,
                "the sign-in was cancelled",
            ));
        }
        match device.poll()? {
            DevicePoll::Approved(grant) => return Ok(grant),
            DevicePoll::Pending { retry_after } => pause = retry_after,
        }
    }
}

fn finish(
    shared: &Weak<Shared>,
    account: AccountId,
    provider: &OAuthProvider,
    purpose: TokenPurpose,
    attempt: &Arc<Attempt>,
    result: Result<Grant, AuthError>,
) -> Result<(), Error> {
    let shared = shared.upgrade().ok_or_else(|| no_attempt(account))?;
    let tokens = shared.oauth_state.tokens(account)?;
    let mut tokens = tokens.lock().map_err(|_| Error::Poisoned)?;
    let mut pending = shared
        .oauth_state
        .pending
        .lock()
        .map_err(|_| Error::Poisoned)?;
    if !pending
        .get(&account)
        .is_some_and(|current| Arc::ptr_eq(attempt, current))
    {
        return Err(no_attempt(account));
    }
    pending.remove(&account);
    drop(pending);
    let row = shared
        .lock()?
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?;
    let result = result.map_err(Error::from).and_then(|grant| {
        require_account_identity(provider, grant.email.as_deref(), row.address.as_str())?;
        keep_refresh(&shared, account, provider, &grant.refresh_token)?;
        tokens.tokens.clear();
        tokens.tokens.insert(
            purpose,
            (provider.without_secret().into_owned(), grant.token),
        );
        Ok(())
    });
    let storage = shared.lock()?;
    let reconnect = result.is_ok()
        && row.settings.is_some_and(|settings| {
            matches!(settings.auth(), Auth::OAuth2(current) if same_grant(&current, provider))
        });
    authorization_result(&storage, account, provider, result)?;
    if reconnect {
        shared.reconnect(account);
    }
    Ok(())
}

fn authorization_result(
    storage: &crate::shared::Locked<'_>,
    account: AccountId,
    provider: &OAuthProvider,
    result: Result<(), Error>,
) -> Result<(), Error> {
    let event = match &result {
        Ok(()) => Event::AuthorizationCompleted {
            account,
            provider: provider.without_secret().into_owned(),
        },
        Err(error) => Event::AuthorizationFailed {
            account,
            // Error may come from the secret store and has no clonable source.
            failure: match error {
                Error::Auth(error) => Error::Auth(error.clone()).into(),
                _ => fluxmail_proto::Failure::new(
                    fluxmail_proto::FailureKind::Unavailable,
                    error.to_string(),
                ),
            },
        },
    };
    storage.publish(event);
    result
}

/// Gets a valid access token, saving a rotated refresh token before returning it.
pub(crate) fn resolve_token(
    shared: &Shared,
    account: AccountId,
    provider: &OAuthProvider,
    purpose: TokenPurpose,
) -> Result<String, Error> {
    let tokens = shared.oauth_state.tokens(account)?;
    let mut tokens = tokens.lock().map_err(|_| Error::Poisoned)?;
    if shared.lock()?.account(account)?.is_none() {
        return Err(Error::AccountNotFound(account));
    }
    let valid_until = shared.clock.now().saturating_add(EXPIRY_MARGIN);
    if let Some((_, token)) = tokens.tokens.get(&purpose).filter(|(issued_by, token)| {
        same_grant(issued_by, provider) && token.expires_at > valid_until
    }) {
        return Ok(token.access_token.clone());
    }
    let slot = SecretSlot::OAuthRefresh(account);
    let saved = shared.secrets.get(slot)?;
    // The grant names the provider it was made with, with the secret of a
    // custom provider's client that the settings never hold. It is used only
    // for the provider the account is set up with now.
    let saved = saved
        .as_deref()
        .and_then(parse_saved)
        .filter(|saved| !saved.refresh.is_empty() && same_grant(&saved.provider, provider))
        .ok_or_else(|| {
            AuthError::new(AuthErrorKind::Denied, "sign in to this email account first")
        })?;
    let refreshed = shared
        .authorizer
        .refresh(&saved.provider, purpose, saved.refresh)?;
    if let Some(rotated) = refreshed.refresh_token.as_deref() {
        keep_refresh(shared, account, &saved.provider, rotated)?;
    }
    let access_token = refreshed.token.access_token.clone();
    tokens.tokens.insert(
        purpose,
        (
            saved.provider.without_secret().into_owned(),
            refreshed.token,
        ),
    );
    Ok(access_token)
}

fn keep_refresh(
    shared: &Shared,
    account: AccountId,
    provider: &OAuthProvider,
    secret: &str,
) -> Result<(), Error> {
    if secret.is_empty() {
        return Err(AuthError::new(
            AuthErrorKind::Invalid,
            "the provider did not return a refresh token",
        )
        .into());
    }
    if secret.contains('\n') {
        return Err(AuthError::new(
            AuthErrorKind::Invalid,
            "the provider returned a refresh token with a line break",
        )
        .into());
    }
    // Keep the provider and token in one keychain value so they rotate together.
    // A custom provider is kept whole, with its client secret, which the
    // account settings never hold.
    let secret = match provider {
        OAuthProvider::Custom(custom) => {
            let descriptor = serde_json::to_string(custom.as_ref()).map_err(|error| {
                AuthError::new(
                    AuthErrorKind::Invalid,
                    format!("cannot keep the provider's description: {error}"),
                )
            })?;
            format!("{CUSTOM_GRANT}\n{secret}\n{descriptor}")
        }
        _ => format!("{}\n{secret}", provider_name(provider)),
    };
    Ok(shared
        .secrets
        .set(SecretSlot::OAuthRefresh(account), &secret)?)
}

fn provider_name(provider: &OAuthProvider) -> &'static str {
    match provider {
        OAuthProvider::Google => "google",
        OAuthProvider::Microsoft => "microsoft",
        OAuthProvider::Yahoo => "yahoo",
        OAuthProvider::Aol => "aol",
        OAuthProvider::Yandex => "yandex",
        OAuthProvider::Fastmail => "fastmail",
        OAuthProvider::Custom(_) => CUSTOM_GRANT,
    }
}

/// A grant as [`keep_refresh`] saved it.
struct Saved<'a> {
    provider: OAuthProvider,
    refresh: &'a str,
}

/// The provider and refresh token a saved grant names; `None` for a value in
/// no known format.
fn parse_saved(saved: &str) -> Option<Saved<'_>> {
    let (name, rest) = saved.split_once('\n')?;
    if name == CUSTOM_GRANT {
        let (refresh, descriptor) = rest.split_once('\n')?;
        let custom = serde_json::from_str::<CustomOAuth>(descriptor).ok()?;
        return Some(Saved {
            provider: OAuthProvider::Custom(Box::new(custom)),
            refresh,
        });
    }
    Some(Saved {
        provider: provider_of(name)?,
        refresh: rest,
    })
}

/// The built-in provider a stored grant names: the inverse of
/// [`provider_name`], which spells the same snake_case names the settings
/// are serialized with.
fn provider_of(name: &str) -> Option<OAuthProvider> {
    use serde::Deserialize as _;
    use serde::de::{IntoDeserializer, value::Error};
    OAuthProvider::deserialize(IntoDeserializer::<Error>::into_deserializer(name)).ok()
}

/// Whether a grant (and the access tokens made from it) of `left` is one of
/// `right`: the same built-in provider, or the same client at the same
/// server. What only changes how a token is presented (SASL mechanism, client
/// authentication), the scopes and the client secret do not separate grants.
fn same_grant(left: &OAuthProvider, right: &OAuthProvider) -> bool {
    match (left, right) {
        (OAuthProvider::Custom(left), OAuthProvider::Custom(right)) => {
            left.issuer == right.issuer
                && left.token_endpoint == right.token_endpoint
                && left.client_id == right.client_id
        }
        (OAuthProvider::Custom(_), _) | (_, OAuthProvider::Custom(_)) => false,
        _ => left == right,
    }
}

/// Tells the provider to drop the grant kept for `account`, before the engine
/// forgets it. Best effort: whatever goes wrong is logged, never returned,
/// because a removed account must not stay behind for want of the network.
/// Callers hold no storage lock: the provider may take its time.
pub(super) fn revoke_grant(shared: &Shared, account: AccountId) {
    let saved = match shared.secrets.get(SecretSlot::OAuthRefresh(account)) {
        Ok(Some(saved)) => saved,
        Ok(None) => return,
        Err(error) => {
            log::warn!("cannot look up the OAuth grant of removed account {account}: {error}");
            return;
        }
    };
    let Some(saved) = parse_saved(&saved).filter(|saved| !saved.refresh.is_empty()) else {
        log::warn!("the OAuth grant of removed account {account} is not in a known format");
        return;
    };
    if let Err(error) = shared.authorizer.revoke(&saved.provider, saved.refresh) {
        log::warn!(
            "cannot revoke the {} grant of removed account {account}: {error}",
            provider_name(&saved.provider)
        );
    }
}

enum GrantIdentityCheck {
    Verified,
    CheckGoogleMailAlias,
    Different,
    Unidentified,
}

/// A provider must identify the account before the engine can keep its grant.
/// Only Google can establish identity by the gmail.com/googlemail.com alias.
fn grant_identity_check(exact: Option<bool>, google: bool) -> GrantIdentityCheck {
    match exact {
        Some(true) => GrantIdentityCheck::Verified,
        Some(false) => {
            if google {
                GrantIdentityCheck::CheckGoogleMailAlias
            } else {
                GrantIdentityCheck::Different
            }
        }
        None => GrantIdentityCheck::Unidentified,
    }
}

fn require_account_identity(
    provider: &OAuthProvider,
    email: Option<&str>,
    account_address: &str,
) -> Result<(), AuthError> {
    let exact = email.map(|email| email.eq_ignore_ascii_case(account_address));
    let check = grant_identity_check(exact, matches!(provider, OAuthProvider::Google));
    let message = match check {
        GrantIdentityCheck::Verified => return Ok(()),
        GrantIdentityCheck::CheckGoogleMailAlias
            if email.is_some_and(|email| same_google_mail_alias(email, account_address)) =>
        {
            return Ok(());
        }
        GrantIdentityCheck::CheckGoogleMailAlias | GrantIdentityCheck::Different => {
            "the provider signed in a different email address"
        }
        GrantIdentityCheck::Unidentified => {
            "the provider did not identify the authorized email address"
        }
    };
    Err(AuthError::new(AuthErrorKind::Denied, message))
}

fn same_google_mail_alias(left: &str, right: &str) -> bool {
    let (Some((left_name, left_domain)), Some((right_name, right_domain))) =
        (left.rsplit_once('@'), right.rsplit_once('@'))
    else {
        return false;
    };
    let gmail_domain = |domain: &str| {
        domain.eq_ignore_ascii_case("gmail.com") || domain.eq_ignore_ascii_case("googlemail.com")
    };
    left_name.eq_ignore_ascii_case(right_name)
        && gmail_domain(left_domain)
        && gmail_domain(right_domain)
}

fn no_attempt(account: AccountId) -> Error {
    AuthError::new(
        AuthErrorKind::Invalid,
        format!("no authorization is pending for account {account}"),
    )
    .into()
}

/// Runs account removal against the same lock as credential refresh and completion.
pub(super) fn remove_with_grant<T>(
    shared: &Shared,
    account: AccountId,
    remove: impl FnOnce() -> Result<T, Error>,
) -> Result<T, Error> {
    let tokens = shared.oauth_state.tokens(account)?;
    let _serial = tokens.lock().map_err(|_| Error::Poisoned)?;
    let result = remove()?;
    let mut pending = shared
        .oauth_state
        .pending
        .lock()
        .map_err(|_| Error::Poisoned)?;
    if let Some(attempt) = pending.remove(&account) {
        attempt.stop.interrupt();
    }
    drop(pending);
    shared
        .oauth_state
        .tokens
        .lock()
        .map_err(|_| Error::Poisoned)?
        .remove(&account);
    Ok(result)
}

/// Invalidates only the access token used by the live account connection.
pub(crate) fn forget_access(ctx: &crate::shared::Ctx<'_>) -> Result<bool, Error> {
    let Some(settings) = ctx
        .lock()?
        .account(ctx.account)?
        .and_then(|account| account.settings)
    else {
        return Ok(false);
    };
    if !matches!(settings.auth(), Auth::OAuth2(_)) {
        return Ok(false);
    }
    let purpose = if matches!(settings, ServerSettings::Graph(_)) {
        TokenPurpose::Graph
    } else {
        TokenPurpose::Mail
    };
    let tokens = ctx.shared.oauth_state.tokens(ctx.account)?;
    let mut tokens = tokens.lock().map_err(|_| Error::Poisoned)?;
    tokens.tokens.remove(&purpose);
    Ok(true)
}

#[cfg(test)]
mod tests;
