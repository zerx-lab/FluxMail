use super::{AuthError, AuthErrorKind, Grant, Token, TokenPurpose};
use crate::driver::credentials;
use crate::shared::Shared;
use crate::testing::{Fixture, imap_settings, manual_sync};
use crate::{
    Authorizer, Clock, Credential, DeviceCode, DevicePoll, Engine, Interrupt, PendingDevice,
    PendingGrant, Refreshed, SecretSlot, Secrets, Storage,
};
use fluxmail_proto::{
    AccountId, Auth, Command, Event, Failure, FailureKind, OAuthProvider, ServerSettings,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::Duration;

struct Stop;
impl Interrupt for Stop {
    fn interrupt(&self) {}
}

struct Browser {
    email: String,
    loopback: mpsc::Receiver<Grant>,
}

impl PendingGrant for Browser {
    fn url(&self) -> &str {
        "https://accounts.example.test/authorize"
    }

    fn wait(&mut self, timeout: Duration) -> Result<Grant, AuthError> {
        self.loopback
            .recv_timeout(timeout)
            .map_err(|_| AuthError::new(AuthErrorKind::TimedOut, "waiting for browser"))
    }

    fn complete(&mut self, redirect_url: &str) -> Result<Grant, AuthError> {
        if redirect_url != "app://callback?code=answer" {
            return Err(AuthError::new(AuthErrorKind::Invalid, "invalid redirect"));
        }
        Ok(grant(&self.email))
    }

    fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::new(Stop)
    }
}

fn grant(email: &str) -> Grant {
    Grant {
        email: Some(email.to_owned()),
        refresh_token: "initial-refresh".into(),
        token: Token {
            access_token: "initial-access".into(),
            expires_at: 1_764_547_260,
        },
    }
}

#[derive(Default)]
struct Provider {
    browser: Mutex<Option<mpsc::Receiver<Grant>>>,
}

impl Authorizer for Provider {
    fn begin(
        &self,
        provider: OAuthProvider,
        purpose: TokenPurpose,
        login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        if (provider, purpose) != (OAuthProvider::Microsoft, TokenPurpose::Graph) {
            return Err(AuthError::new(
                AuthErrorKind::Invalid,
                "expected a Microsoft Graph grant",
            ));
        }
        let email = login_hint
            .ok_or_else(|| AuthError::new(AuthErrorKind::Invalid, "grant has no login hint"))?
            .to_ascii_uppercase();
        let loopback = self.browser.lock().unwrap().take().ok_or_else(|| {
            AuthError::new(AuthErrorKind::NotConfigured, "no scripted browser grant")
        })?;
        Ok(Box::new(Browser { email, loopback }))
    }

    fn refresh(
        &self,
        provider: OAuthProvider,
        purpose: TokenPurpose,
        secret: &str,
    ) -> Result<Refreshed, AuthError> {
        if provider != OAuthProvider::Microsoft {
            return Err(AuthError::new(
                AuthErrorKind::Invalid,
                "expected a Microsoft refresh",
            ));
        }
        let (expected, access, rotated) = match purpose {
            TokenPurpose::Mail => (
                "initial-refresh",
                "mail-access",
                Some("rotated-refresh".into()),
            ),
            TokenPurpose::Graph => ("rotated-refresh", "graph-access", None),
            TokenPurpose::GmailPubSub => {
                return Err(AuthError::new(
                    AuthErrorKind::Invalid,
                    "expected a Microsoft refresh",
                ));
            }
        };
        if secret != expected {
            return Err(AuthError::new(
                AuthErrorKind::Denied,
                format!("unexpected refresh token for {purpose:?}"),
            ));
        }
        Ok(Refreshed {
            token: Token {
                access_token: access.into(),
                expires_at: i64::MAX,
            },
            refresh_token: rotated,
        })
    }

    // Microsoft has no revocation endpoint: there is nothing to ask.
    fn revoke(&self, _: OAuthProvider, _: &str) -> Result<(), AuthError> {
        Ok(())
    }
}

#[test]
fn oauth_grant_is_bound_to_resource_and_rotation_survives_restart() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let mut services = fx.services();
    let (_loopback, incoming) = mpsc::channel();
    services.authorizer = Box::new(Provider {
        browser: Mutex::new(Some(incoming)),
    });
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    let provider = OAuthProvider::Microsoft;
    let auth = Auth::OAuth2(provider);
    engine
        .execute(Command::Authorize {
            account: id,
            provider,
        })
        .unwrap();
    assert!(
        matches!(events.try_recv().unwrap(), Event::AuthorizationRequested { account, .. } if account == id)
    );
    engine
        .execute(Command::CompleteAuthorization {
            account: id,
            redirect_url: "app://callback?code=answer".into(),
        })
        .unwrap();
    assert_eq!(
        events.try_recv().unwrap(),
        Event::AuthorizationCompleted {
            account: id,
            provider
        }
    );
    let token =
        credentials::resolve_for(&engine.shared, id, auth, None, TokenPurpose::Graph).unwrap();
    assert!(matches!(
        token.credential(),
        Credential::Bearer("initial-access")
    ));
    let token = credentials::resolve(&engine.shared, id, auth, None).unwrap();
    assert!(matches!(
        token.credential(),
        Credential::Bearer("mail-access")
    ));
    drop(engine);

    fx.clock.set(fx.clock.now() + 3600);
    let mut services = fx.services();
    services.authorizer = Box::new(Provider::default());
    let engine = Engine::new(services, manual_sync(10));
    let token =
        credentials::resolve_for(&engine.shared, id, auth, None, TokenPurpose::Graph).unwrap();
    assert!(matches!(
        token.credential(),
        Credential::Bearer("graph-access")
    ));
    let wrong = credentials::resolve(
        &engine.shared,
        id,
        Auth::OAuth2(OAuthProvider::Google),
        None,
    );
    assert!(matches!(wrong, Err(crate::Error::Auth(error)) if error.kind == AuthErrorKind::Denied));
    engine.execute(Command::RemoveAccount { id }).unwrap();
    assert_eq!(fx.secrets.get(SecretSlot::OAuthRefresh(id)).unwrap(), None);
}

#[test]
fn loopback_callback_cannot_authorize_a_different_email() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let mut services = fx.services();
    let (loopback, incoming) = mpsc::channel();
    services.authorizer = Box::new(Provider {
        browser: Mutex::new(Some(incoming)),
    });
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    engine
        .execute(Command::Authorize {
            account,
            provider: OAuthProvider::Microsoft,
        })
        .unwrap();
    events.try_recv().unwrap();
    loopback.send(grant("someone-else@example.com")).unwrap();
    assert!(
        matches!(events.recv_blocking().unwrap(), Event::AuthorizationFailed {
        account: failed, failure: Failure { kind: FailureKind::Unauthenticated, .. },
    } if failed == account)
    );
    assert_eq!(
        fx.secrets.get(SecretSlot::OAuthRefresh(account)).unwrap(),
        None
    );
}

#[test]
fn google_oauth_recognizes_the_same_gmail_and_googlemail_address() {
    use super::same_address;

    assert!(same_address(
        OAuthProvider::Google,
        "ADA@GMAIL.COM",
        "ada@googlemail.com"
    ));
    assert!(!same_address(
        OAuthProvider::Google,
        "else@gmail.com",
        "ada@googlemail.com"
    ));
    assert!(!same_address(
        OAuthProvider::Google,
        "ada@example.com",
        "ada@googlemail.com"
    ));
    assert!(!same_address(
        OAuthProvider::Microsoft,
        "ada@gmail.com",
        "ada@googlemail.com"
    ));
}

#[test]
fn api_token_is_a_bearer_on_configuration_and_reconnect() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let raw = "api-token";
    let engine = Engine::new(fx.services(), manual_sync(10));
    let supplied = credentials::resolve(&engine.shared, account, Auth::Token, Some(raw)).unwrap();
    assert!(matches!(
        supplied.credential(),
        Credential::Bearer("api-token")
    ));
    fx.secrets.set(SecretSlot::Password(account), raw).unwrap();
    let stored = credentials::resolve(&engine.shared, account, Auth::Token, None).unwrap();
    assert!(matches!(
        stored.credential(),
        Credential::Bearer("api-token")
    ));
    assert!(credentials::kept(Auth::Token, Some("invalid\r\nvalue")).is_err());
}

const CODE_EXPIRES_AT: i64 = 1_764_548_160;

/// A device sign-in that answers its polls from a script and says when it
/// is dropped, which is when the sign-in's thread ends.
struct Device {
    code: DeviceCode,
    polls: VecDeque<Result<DevicePoll, AuthError>>,
    ended: mpsc::Sender<()>,
}

impl PendingDevice for Device {
    fn code(&self) -> &DeviceCode {
        &self.code
    }

    fn poll(&mut self) -> Result<DevicePoll, AuthError> {
        self.polls
            .pop_front()
            .unwrap_or_else(|| Err(AuthError::new(AuthErrorKind::Invalid, "polled too often")))
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.ended.send(()).ok();
    }
}

fn pending() -> Result<DevicePoll, AuthError> {
    Ok(DevicePoll::Pending {
        retry_after: Duration::ZERO,
    })
}

/// Hands out one scripted device sign-in, for Microsoft Graph only.
struct DeviceProvider {
    device: Mutex<Option<Device>>,
}

impl DeviceProvider {
    fn new(
        polls: impl IntoIterator<Item = Result<DevicePoll, AuthError>>,
    ) -> (Self, mpsc::Receiver<()>) {
        let (ended, dropped) = mpsc::channel();
        let device = Device {
            code: DeviceCode {
                user_code: "WDJB-MJHT".into(),
                verification_uri: "https://login.example.test/device".into(),
                expires_at: CODE_EXPIRES_AT,
                interval: Duration::ZERO,
            },
            polls: polls.into_iter().collect(),
            ended,
        };
        let provider = Self {
            device: Mutex::new(Some(device)),
        };
        (provider, dropped)
    }
}

impl Authorizer for DeviceProvider {
    fn begin(
        &self,
        _provider: OAuthProvider,
        _purpose: TokenPurpose,
        _login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        Err(AuthError::new(AuthErrorKind::Invalid, "no browser sign-in"))
    }

    fn refresh(
        &self,
        _provider: OAuthProvider,
        _purpose: TokenPurpose,
        _refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        Err(AuthError::new(AuthErrorKind::Invalid, "no refresh"))
    }

    fn revoke(&self, _provider: OAuthProvider, _refresh_token: &str) -> Result<(), AuthError> {
        Ok(())
    }

    fn begin_device(
        &self,
        provider: OAuthProvider,
        purpose: TokenPurpose,
    ) -> Result<Box<dyn PendingDevice>, AuthError> {
        if (provider, purpose) != (OAuthProvider::Microsoft, TokenPurpose::Graph) {
            return Err(AuthError::new(
                AuthErrorKind::Invalid,
                "expected a Microsoft Graph device grant",
            ));
        }
        let device = self.device.lock().unwrap().take().ok_or_else(|| {
            AuthError::new(AuthErrorKind::NotConfigured, "no scripted device grant")
        })?;
        Ok(Box::new(device))
    }
}

fn device_engine(
    fx: &Fixture,
    polls: impl IntoIterator<Item = Result<DevicePoll, AuthError>>,
) -> (Engine, async_channel::Receiver<Event>, mpsc::Receiver<()>) {
    let (provider, dropped) = DeviceProvider::new(polls);
    let mut services = fx.services();
    services.authorizer = Box::new(provider);
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    (engine, events, dropped)
}

#[test]
fn device_code_sign_in_is_announced_polled_and_kept() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let provider = OAuthProvider::Microsoft;
    let polls = [
        pending(),
        pending(),
        Ok(DevicePoll::Approved(grant("ADA@example.com"))),
    ];
    let (engine, events, dropped) = device_engine(&fx, polls);
    engine
        .execute(Command::AuthorizeWithDeviceCode {
            account: id,
            provider,
        })
        .unwrap();
    assert_eq!(
        events.try_recv().unwrap(),
        Event::DeviceCodeIssued {
            account: id,
            provider,
            user_code: "WDJB-MJHT".into(),
            verification_uri: "https://login.example.test/device".into(),
            expires_at: CODE_EXPIRES_AT,
        }
    );
    assert_eq!(
        events.recv_blocking().unwrap(),
        Event::AuthorizationCompleted {
            account: id,
            provider
        }
    );
    dropped.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(
        fx.secrets.get(SecretSlot::OAuthRefresh(id)).unwrap(),
        Some("microsoft\ninitial-refresh".to_owned())
    );
    let token = credentials::resolve_for(
        &engine.shared,
        id,
        Auth::OAuth2(provider),
        None,
        TokenPurpose::Graph,
    )
    .unwrap();
    assert!(matches!(
        token.credential(),
        Credential::Bearer("initial-access")
    ));
}

#[test]
fn a_failed_poll_ends_the_device_sign_in_without_keeping_anything() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let denied = AuthError::new(AuthErrorKind::Denied, "access_denied");
    let wrong_person = Ok(DevicePoll::Approved(grant("someone-else@example.com")));
    for polls in [vec![pending(), Err(denied)], vec![wrong_person]] {
        let (engine, events, _dropped) = device_engine(&fx, polls);
        engine
            .execute(Command::AuthorizeWithDeviceCode {
                account: id,
                provider: OAuthProvider::Microsoft,
            })
            .unwrap();
        assert!(matches!(
            events.try_recv().unwrap(),
            Event::DeviceCodeIssued { .. }
        ));
        assert!(matches!(
            events.recv_blocking().unwrap(),
            Event::AuthorizationFailed {
                account,
                failure: Failure { kind: FailureKind::Unauthenticated, .. },
            } if account == id
        ));
        assert_eq!(fx.secrets.get(SecretSlot::OAuthRefresh(id)).unwrap(), None);
    }
}

#[test]
fn an_authorizer_without_the_device_grant_is_unsupported() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let mut services = fx.services();
    services.authorizer = Box::new(Provider::default());
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    let error = engine
        .execute(Command::AuthorizeWithDeviceCode {
            account: id,
            provider: OAuthProvider::Google,
        })
        .unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::Unsupported);
    assert!(matches!(
        events.try_recv().unwrap(),
        Event::AuthorizationFailed {
            account,
            failure: Failure { kind: FailureKind::Unsupported, .. },
        } if account == id
    ));
}

#[test]
fn a_device_sign_in_takes_no_redirect_and_ends_with_its_account() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    // The pause after the first poll outlasts the test: only an interrupt
    // can end it.
    let hour = Ok(DevicePoll::Pending {
        retry_after: Duration::from_secs(3600),
    });
    let (engine, events, dropped) = device_engine(&fx, [hour]);
    engine
        .execute(Command::AuthorizeWithDeviceCode {
            account: id,
            provider: OAuthProvider::Microsoft,
        })
        .unwrap();
    assert!(matches!(
        events.try_recv().unwrap(),
        Event::DeviceCodeIssued { .. }
    ));
    let error = engine
        .execute(Command::CompleteAuthorization {
            account: id,
            redirect_url: "app://callback?code=answer".into(),
        })
        .unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);
    assert!(dropped.try_recv().is_err());
    engine.execute(Command::RemoveAccount { id }).unwrap();
    dropped.recv_timeout(Duration::from_secs(10)).unwrap();
}

/// An authorizer that records what the engine asks when an account goes away.
#[derive(Default)]
struct Recording {
    /// Each revocation: the provider, the refresh token, and whether another
    /// thread could take the storage lock while the provider was asked.
    revoked: Arc<Mutex<Vec<(OAuthProvider, String, bool)>>>,
    /// Fails every revocation.
    fail: bool,
    /// The engine's state, to look at its storage lock from outside.
    shared: Arc<Mutex<Weak<Shared>>>,
}

impl Authorizer for Recording {
    fn begin(
        &self,
        _: OAuthProvider,
        _: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        Err(AuthError::new(AuthErrorKind::Invalid, "no sign-in here"))
    }

    fn refresh(&self, _: OAuthProvider, _: TokenPurpose, _: &str) -> Result<Refreshed, AuthError> {
        // What a provider says of a grant made before a scope was required.
        Err(AuthError::new(
            AuthErrorKind::Denied,
            "Google: the grant lacks the scope https://www.googleapis.com/auth/gmail.settings.basic",
        ))
    }

    fn revoke(&self, provider: OAuthProvider, refresh_token: &str) -> Result<(), AuthError> {
        let shared = self.shared.lock().unwrap().upgrade();
        let storage_free = shared.is_some_and(|shared| {
            let (sender, receiver) = mpsc::channel();
            thread::spawn(move || {
                drop(shared.lock());
                sender.send(()).ok();
            });
            receiver.recv_timeout(Duration::from_secs(5)).is_ok()
        });
        self.revoked
            .lock()
            .unwrap()
            .push((provider, refresh_token.to_owned(), storage_free));
        if self.fail {
            return Err(AuthError::new(
                AuthErrorKind::Unreachable,
                "the revocation endpoint is down",
            ));
        }
        Ok(())
    }
}

/// An account signed in with `provider`, holding `grant` in the secret store.
fn oauth_account(fx: &Fixture, provider: OAuthProvider, grant: &str) -> AccountId {
    let id = fx.account("ada@example.com").id;
    let mut settings = imap_settings();
    settings.auth = Auth::OAuth2(provider);
    fx.storage
        .clone()
        .set_account_settings(id, &ServerSettings::Imap(settings))
        .unwrap();
    fx.secrets.set(SecretSlot::OAuthRefresh(id), grant).unwrap();
    id
}

/// Removes account `id` and returns what the provider was asked.
fn remove(fx: &Fixture, id: AccountId, fail: bool) -> Vec<(OAuthProvider, String, bool)> {
    let recording = Recording {
        fail,
        ..Recording::default()
    };
    let revoked = Arc::clone(&recording.revoked);
    let shared = Arc::clone(&recording.shared);
    let mut services = fx.services();
    services.authorizer = Box::new(recording);
    let engine = Engine::new(services, manual_sync(10));
    *shared.lock().unwrap() = Arc::downgrade(&engine.shared);
    engine.execute(Command::RemoveAccount { id }).unwrap();
    assert!(fx.storage.clone().account(id).unwrap().is_none());
    assert_eq!(fx.secrets.get(SecretSlot::OAuthRefresh(id)).unwrap(), None);
    revoked.lock().unwrap().clone()
}

#[test]
fn removing_an_account_gives_its_grant_back_outside_the_storage_lock() {
    let fx = Fixture::new();
    let id = oauth_account(&fx, OAuthProvider::Google, "google\nrefresh-1");
    assert_eq!(
        remove(&fx, id, false),
        [(OAuthProvider::Google, "refresh-1".to_owned(), true)]
    );
}

#[test]
fn a_failed_revocation_does_not_keep_the_account_or_its_grant() {
    let fx = Fixture::new();
    let id = oauth_account(&fx, OAuthProvider::Fastmail, "fastmail\nrefresh-1");
    assert_eq!(
        remove(&fx, id, true),
        [(OAuthProvider::Fastmail, "refresh-1".to_owned(), true)]
    );
}

#[test]
fn an_account_still_signing_in_gives_its_grant_back_too() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    fx.secrets
        .set(SecretSlot::OAuthRefresh(id), "yandex\nrefresh-2")
        .unwrap();
    assert_eq!(
        remove(&fx, id, false),
        [(OAuthProvider::Yandex, "refresh-2".to_owned(), true)]
    );
}

#[test]
fn only_a_readable_grant_of_an_oauth_account_is_revoked() {
    // A password account asks nothing, whatever a stale grant says.
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    fx.storage
        .clone()
        .set_account_settings(id, &ServerSettings::Imap(imap_settings()))
        .unwrap();
    fx.secrets
        .set(SecretSlot::OAuthRefresh(id), "google\nstale")
        .unwrap();
    assert!(remove(&fx, id, false).is_empty());

    // So does a grant in no format the engine wrote.
    for grant in ["no-provider-line", "unknown\nrefresh", "google\n"] {
        let fx = Fixture::new();
        let id = oauth_account(&fx, OAuthProvider::Google, grant);
        assert!(remove(&fx, id, false).is_empty(), "{grant:?}");
    }
}

#[test]
fn a_grant_that_lacks_a_newly_required_scope_asks_for_a_new_sign_in() {
    let fx = Fixture::new();
    let id = oauth_account(&fx, OAuthProvider::Google, "google\nrefresh-1");
    let mut services = fx.services();
    services.authorizer = Box::new(Recording::default());
    let engine = Engine::new(services, manual_sync(10));
    let Err(error) = credentials::resolve(
        &engine.shared,
        id,
        Auth::OAuth2(OAuthProvider::Google),
        None,
    ) else {
        panic!("a refresh without the scope must not yield a token");
    };
    let failure = Failure::from(error);
    assert_eq!(failure.kind, FailureKind::Unauthenticated);
    assert!(
        failure.message.contains("gmail.settings.basic"),
        "{failure:?}"
    );
}

#[test]
fn stored_provider_names_name_their_provider_back() {
    use super::{provider_name, provider_of};
    use OAuthProvider::{Aol, Fastmail, Google, Microsoft, Yahoo, Yandex};

    for provider in [Google, Microsoft, Yahoo, Aol, Yandex, Fastmail] {
        assert_eq!(provider_of(provider_name(provider)), Some(provider));
    }
    assert_eq!(provider_of("Google"), None);
    assert_eq!(provider_of(""), None);
}

#[test]
fn a_gmail_account_asks_for_the_pubsub_permission_only_when_it_names_a_subscription() {
    use fluxmail_proto::{GmailPubSub, GmailSettings, ServerSettings};

    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let engine = Engine::new(fx.services(), manual_sync(10));
    let purpose = |settings: &ServerSettings| {
        fx.storage
            .clone()
            .set_account_settings(id, settings)
            .unwrap();
        engine.sign_in_target(id, OAuthProvider::Google).unwrap().1
    };
    assert_eq!(
        purpose(&ServerSettings::Gmail(GmailSettings::default())),
        TokenPurpose::Mail
    );
    assert_eq!(
        purpose(&ServerSettings::Gmail(GmailSettings {
            pubsub: Some(GmailPubSub {
                topic: "projects/p/topics/t".to_owned(),
                subscription: "projects/p/subscriptions/s".to_owned(),
            }),
        })),
        TokenPurpose::GmailPubSub
    );
}
