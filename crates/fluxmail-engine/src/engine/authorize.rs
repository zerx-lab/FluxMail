//! OAuth grants, browser callbacks and per-resource access tokens.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::Duration;

use fluxmail_proto::{AccountId, Auth, Event, OAuthProvider, ServerSettings};

use super::Engine;
use crate::shared::Shared;
use crate::{
    AuthError, AuthErrorKind, Error, Grant, Interrupt, PendingGrant, SecretSlot, Token,
    TokenPurpose,
};

const BROWSER_TIMEOUT: Duration = Duration::from_secs(300);
const CALLBACK_INTERVAL: Duration = Duration::from_millis(100);
const EXPIRY_MARGIN: i64 = 30;

#[derive(Default)]
pub(crate) struct OAuthState {
    pending: Mutex<HashMap<AccountId, Arc<Attempt>>>,
    tokens: Mutex<HashMap<AccountId, Arc<Mutex<AccessTokens>>>>,
}

#[derive(Default)]
struct AccessTokens {
    tokens: HashMap<(OAuthProvider, TokenPurpose), Token>,
}

struct Attempt {
    manual: mpsc::Sender<Callback>,
    stop: Arc<dyn Interrupt>,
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
        let row = self
            .shared
            .lock()?
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        let purpose = match (provider, row.settings.as_ref()) {
            (OAuthProvider::Microsoft, None | Some(ServerSettings::Graph)) => TokenPurpose::Graph,
            _ => TokenPurpose::Mail,
        };
        let begin = self
            .shared
            .authorizer
            .begin(provider, purpose, Some(row.address.as_str()));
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
        let grant = match begin {
            Ok(grant) => grant,
            Err(error) => {
                return authorization_result(&storage, account, provider, Err(error.into()));
            }
        };
        let url = grant.url().to_owned();
        let (manual, incoming) = mpsc::channel();
        let attempt = Arc::new(Attempt {
            manual,
            stop: grant.interrupter(),
        });
        let shared = Arc::downgrade(&self.shared);
        let worker_attempt = Arc::clone(&attempt);
        let spawned = thread::Builder::new()
            .name(format!("fluxmail-authorize-{account}"))
            .spawn(move || {
                let (result, reply) = await_browser(grant, &incoming);
                let result = finish(&shared, account, provider, purpose, &worker_attempt, result);
                if let Some(reply) = reply {
                    reply.send(result).ok();
                }
            });
        if let Err(error) = spawned {
            let error = AuthError::new(
                AuthErrorKind::Unreachable,
                format!("cannot start sign-in: {error}"),
            );
            return authorization_result(&storage, account, provider, Err(error.into()));
        }
        if let Some(previous) = pending.insert(account, attempt) {
            previous.stop.interrupt();
        }
        storage.publish(Event::AuthorizationRequested {
            account,
            provider,
            url,
        });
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
            attempt
                .manual
                .send(Callback {
                    url: redirect_url,
                    reply,
                })
                .map_err(|_| no_attempt(account))?;
        }
        result.recv().map_err(|_| no_attempt(account))?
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

fn finish(
    shared: &Weak<Shared>,
    account: AccountId,
    provider: OAuthProvider,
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
        match grant.email.as_deref() {
            Some(email) if same_address(provider, email, row.address.as_str()) => {}
            Some(_) => {
                return Err(AuthError::new(
                    AuthErrorKind::Denied,
                    "the provider signed in a different email address",
                )
                .into());
            }
            None => {
                return Err(AuthError::new(
                    AuthErrorKind::Denied,
                    "the provider did not identify the authorized email address",
                )
                .into());
            }
        }
        keep_refresh(&shared, account, provider, &grant.refresh_token)?;
        tokens.tokens.clear();
        tokens.tokens.insert((provider, purpose), grant.token);
        Ok(())
    });
    let storage = shared.lock()?;
    let reconnect = result.is_ok()
        && row
            .settings
            .is_some_and(|settings| settings.auth() == Auth::OAuth2(provider));
    authorization_result(&storage, account, provider, result)?;
    if reconnect {
        shared.reconnect(account);
    }
    Ok(())
}

fn authorization_result(
    storage: &crate::shared::Locked<'_>,
    account: AccountId,
    provider: OAuthProvider,
    result: Result<(), Error>,
) -> Result<(), Error> {
    let event = match &result {
        Ok(()) => Event::AuthorizationCompleted { account, provider },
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
    provider: OAuthProvider,
    purpose: TokenPurpose,
) -> Result<String, Error> {
    let tokens = shared.oauth_state.tokens(account)?;
    let mut tokens = tokens.lock().map_err(|_| Error::Poisoned)?;
    if shared.lock()?.account(account)?.is_none() {
        return Err(Error::AccountNotFound(account));
    }
    let key = (provider, purpose);
    let valid_until = shared.clock.now().saturating_add(EXPIRY_MARGIN);
    if let Some(token) = tokens
        .tokens
        .get(&key)
        .filter(|token| token.expires_at > valid_until)
    {
        return Ok(token.access_token.clone());
    }
    let slot = SecretSlot::OAuthRefresh(account);
    let saved = shared.secrets.get(slot)?;
    let refresh = saved
        .as_deref()
        .and_then(|saved| saved.split_once('\n'))
        .filter(|(stored_provider, refresh)| {
            *stored_provider == provider_name(provider) && !refresh.is_empty()
        })
        .map(|(_, refresh)| refresh)
        .ok_or_else(|| {
            AuthError::new(AuthErrorKind::Denied, "sign in to this email account first")
        })?;
    let refreshed = shared.authorizer.refresh(provider, purpose, refresh)?;
    if let Some(rotated) = refreshed.refresh_token.as_deref() {
        keep_refresh(shared, account, provider, rotated)?;
    }
    let access_token = refreshed.token.access_token.clone();
    tokens.tokens.insert(key, refreshed.token);
    Ok(access_token)
}

fn keep_refresh(
    shared: &Shared,
    account: AccountId,
    provider: OAuthProvider,
    secret: &str,
) -> Result<(), Error> {
    if secret.is_empty() {
        return Err(AuthError::new(
            AuthErrorKind::Invalid,
            "the provider did not return a refresh token",
        )
        .into());
    }
    // Keep the provider and token in one keychain value so they rotate together.
    let secret = format!("{}\n{secret}", provider_name(provider));
    Ok(shared
        .secrets
        .set(SecretSlot::OAuthRefresh(account), &secret)?)
}

fn provider_name(provider: OAuthProvider) -> &'static str {
    match provider {
        OAuthProvider::Google => "google",
        OAuthProvider::Microsoft => "microsoft",
        OAuthProvider::Yahoo => "yahoo",
    }
}

fn same_address(provider: OAuthProvider, left: &str, right: &str) -> bool {
    if left.eq_ignore_ascii_case(right) {
        return true;
    }
    if provider != OAuthProvider::Google {
        return false;
    }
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
    let Auth::OAuth2(provider) = settings.auth() else {
        return Ok(false);
    };
    let purpose = if settings == ServerSettings::Graph {
        TokenPurpose::Graph
    } else {
        TokenPurpose::Mail
    };
    let tokens = ctx.shared.oauth_state.tokens(ctx.account)?;
    let mut tokens = tokens.lock().map_err(|_| Error::Poisoned)?;
    tokens.tokens.remove(&(provider, purpose));
    Ok(true)
}

#[cfg(test)]
mod tests;
