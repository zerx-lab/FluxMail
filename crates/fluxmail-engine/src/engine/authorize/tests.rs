use super::{AuthError, AuthErrorKind, Grant, Token, TokenPurpose};
use crate::driver::credentials;
use crate::shared::Shared;
use crate::testing::{Fixture, imap_settings, manual_sync};
use crate::{
    Authorizer, ClientRegistration, Clock, Credential, DeviceCode, DevicePoll, Engine, Interrupt,
    PendingDevice, PendingGrant, Refreshed, SecretSlot, Secrets, SecretsError, Storage,
};
use fluxmail_proto::{
    AccountId, Auth, Command, CustomOAuth, Event, Failure, FailureKind, OAuthClientAuth,
    OAuthProvider, OAuthSasl, Query, Response, ServerSettings,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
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
    /// The provider's answer was taken.
    answered: bool,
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
        self.answered = redirect_url.starts_with("app://callback?code=");
        if redirect_url != "app://callback?code=answer" {
            return Err(AuthError::new(AuthErrorKind::Invalid, "invalid redirect"));
        }
        Ok(grant(&self.email))
    }

    fn is_open(&self) -> bool {
        !self.answered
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
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        if !matches!(
            (provider, purpose),
            (OAuthProvider::Microsoft, TokenPurpose::Graph)
                | (OAuthProvider::Google, TokenPurpose::Mail)
        ) {
            return Err(AuthError::new(
                AuthErrorKind::Invalid,
                "expected a Microsoft Graph or Google mail grant",
            ));
        }
        let email = login_hint
            .ok_or_else(|| AuthError::new(AuthErrorKind::Invalid, "grant has no login hint"))?
            .to_ascii_uppercase();
        let loopback = self.browser.lock().unwrap().take().ok_or_else(|| {
            AuthError::new(AuthErrorKind::NotConfigured, "no scripted browser grant")
        })?;
        Ok(Box::new(Browser {
            email,
            loopback,
            answered: false,
        }))
    }

    fn refresh(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        secret: &str,
    ) -> Result<Refreshed, AuthError> {
        if *provider != OAuthProvider::Microsoft {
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
            TokenPurpose::GmailPubSub | TokenPurpose::GraphContacts => {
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
    fn revoke(&self, _: &OAuthProvider, _: &str) -> Result<(), AuthError> {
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
    let auth = Auth::OAuth2(provider.clone());
    engine
        .execute(Command::Authorize {
            account: id,
            provider: provider.clone(),
            settings: None,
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
        credentials::resolve_for(&engine.shared, id, &auth, None, TokenPurpose::Graph).unwrap();
    assert!(matches!(
        token.credential(),
        Credential::Bearer("initial-access")
    ));
    let token = credentials::resolve(&engine.shared, id, &auth, None).unwrap();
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
        credentials::resolve_for(&engine.shared, id, &auth, None, TokenPurpose::Graph).unwrap();
    assert!(matches!(
        token.credential(),
        Credential::Bearer("graph-access")
    ));
    let wrong = credentials::resolve(
        &engine.shared,
        id,
        &Auth::OAuth2(OAuthProvider::Google),
        None,
    );
    assert!(matches!(wrong, Err(crate::Error::Auth(error)) if error.kind == AuthErrorKind::Denied));
    engine.execute(Command::RemoveAccount { id }).unwrap();
    assert_eq!(fx.secrets.get(SecretSlot::OAuthRefresh(id)).unwrap(), None);
}

#[test]
fn a_loopback_grant_must_identify_the_account_before_the_engine_keeps_it() {
    for (provider, email, accepted) in [
        (OAuthProvider::Microsoft, Some("ADA@GOOGLEMAIL.COM"), true),
        (OAuthProvider::Microsoft, Some("ada@gmail.com"), false),
        (OAuthProvider::Microsoft, None, false),
        (OAuthProvider::Google, Some("ADA@GMAIL.COM"), true),
        (OAuthProvider::Google, Some("else@gmail.com"), false),
        (OAuthProvider::Google, Some("ada@example.com"), false),
        (OAuthProvider::Google, None, false),
    ] {
        let fx = Fixture::new();
        let account = fx.account("ada@googlemail.com").id;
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
                provider: provider.clone(),
                settings: None,
            })
            .unwrap();
        assert!(matches!(
            events.try_recv().unwrap(),
            Event::AuthorizationRequested { account: requested, .. } if requested == account
        ));
        let mut returned = grant(email.unwrap_or_default());
        if email.is_none() {
            returned.email = None;
        }
        loopback.send(returned).unwrap();
        let outcome = events.recv_blocking().unwrap();
        let saved = fx.secrets.get(SecretSlot::OAuthRefresh(account)).unwrap();
        if accepted {
            assert_eq!(outcome, Event::AuthorizationCompleted { account, provider });
            assert!(saved.is_some());
        } else {
            // Another address is said apart from an answer that names none.
            let expected = if email.is_some() {
                FailureKind::WrongAddress
            } else {
                FailureKind::Unauthenticated
            };
            assert!(
                matches!(&outcome, Event::AuthorizationFailed { account: failed, failure }
                    if *failed == account && failure.kind == expected),
                "{provider:?}, {email:?}: {outcome:?}"
            );
            assert_eq!(saved, None);
        }
    }
}

/// A provider that honours only the grant `shared`, and what is said of a
/// sign-in made on another device.
struct Elsewhere(Result<Option<&'static str>, AuthErrorKind>);

impl Authorizer for Elsewhere {
    fn begin(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        Err(AuthError::new(AuthErrorKind::NotConfigured, "no sign-in"))
    }

    fn refresh(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        secret: &str,
    ) -> Result<Refreshed, AuthError> {
        if secret != "shared" {
            return Err(AuthError::new(AuthErrorKind::Denied, "refused"));
        }
        Ok(Refreshed {
            token: Token {
                access_token: "access".into(),
                expires_at: i64::MAX,
            },
            refresh_token: None,
        })
    }

    fn held(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        address: &str,
    ) -> Result<Option<String>, AuthError> {
        let expected = (&OAuthProvider::Google, TokenPurpose::Mail, "ada@gmail.com");
        if (provider, purpose, address) != expected {
            return Err(AuthError::new(AuthErrorKind::Invalid, "another account"));
        }
        match self.0 {
            Ok(held) => Ok(held.map(str::to_owned)),
            Err(kind) => Err(AuthError::new(kind, "lookup")),
        }
    }

    fn revoke(&self, _: &OAuthProvider, _: &str) -> Result<(), AuthError> {
        Ok(())
    }
}

#[test]
fn a_sign_in_made_on_another_device_serves_an_account_without_a_working_one() {
    for (own, elsewhere, expected) in [
        (None, Ok(Some("shared")), Ok("google\nshared")),
        (
            Some("google\nold"),
            Ok(Some("shared")),
            Ok("google\nshared"),
        ),
        // The account went over from another provider.
        (Some("yahoo\nold"), Ok(Some("shared")), Ok("google\nshared")),
        // One that works is not given up, whatever there is elsewhere.
        (
            Some("google\nshared"),
            Ok(Some("other")),
            Ok("google\nshared"),
        ),
        (None, Ok(None), Err(AuthErrorKind::Denied)),
        // The one elsewhere is the one just refused, or is refused too.
        (
            Some("google\nold"),
            Ok(Some("old")),
            Err(AuthErrorKind::Denied),
        ),
        (None, Ok(Some("other")), Err(AuthErrorKind::Denied)),
        // Without an answer an account that has no grant is tried again, and
        // one whose grant is refused has to be signed in.
        (
            None,
            Err(AuthErrorKind::Unreachable),
            Err(AuthErrorKind::Unreachable),
        ),
        (
            Some("google\nold"),
            Err(AuthErrorKind::Unreachable),
            Err(AuthErrorKind::Denied),
        ),
    ] {
        let fx = Fixture::new();
        let id = fx.account("ada@gmail.com").id;
        let slot = SecretSlot::OAuthRefresh(id);
        if let Some(own) = own {
            fx.secrets.set(slot, own).unwrap();
        }
        let mut services = fx.services();
        services.authorizer = Box::new(Elsewhere(elsewhere));
        let engine = Engine::new(services, manual_sync(10));
        let result = credentials::resolve(
            &engine.shared,
            id,
            &Auth::OAuth2(OAuthProvider::Google),
            None,
        );
        let kept = fx.secrets.get(slot).unwrap();
        match (result, expected) {
            (Ok(token), Ok(secret)) => {
                assert!(matches!(token.credential(), Credential::Bearer("access")));
                assert_eq!(kept.as_deref(), Some(secret));
            }
            (Err(crate::Error::Auth(error)), Err(kind)) => {
                assert_eq!(error.kind, kind, "{own:?}, {elsewhere:?}");
                assert_eq!(kept.as_deref(), own);
            }
            (result, _) => panic!("{own:?}, {elsewhere:?}: signed in: {}", result.is_ok()),
        }
    }
}

#[test]
fn api_token_is_a_bearer_on_configuration_and_reconnect() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let raw = "api-token";
    let engine = Engine::new(fx.services(), manual_sync(10));
    let supplied = credentials::resolve(&engine.shared, account, &Auth::Token, Some(raw)).unwrap();
    assert!(matches!(
        supplied.credential(),
        Credential::Bearer("api-token")
    ));
    fx.secrets.set(SecretSlot::Password(account), raw).unwrap();
    let stored = credentials::resolve(&engine.shared, account, &Auth::Token, None).unwrap();
    assert!(matches!(
        stored.credential(),
        Credential::Bearer("api-token")
    ));
    assert!(credentials::kept(&Auth::Token, Some("invalid\r\nvalue")).is_err());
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
        _provider: &OAuthProvider,
        _purpose: TokenPurpose,
        _login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        Err(AuthError::new(AuthErrorKind::Invalid, "no browser sign-in"))
    }

    fn refresh(
        &self,
        _provider: &OAuthProvider,
        _purpose: TokenPurpose,
        _refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        Err(AuthError::new(AuthErrorKind::Invalid, "no refresh"))
    }

    fn revoke(&self, _provider: &OAuthProvider, _refresh_token: &str) -> Result<(), AuthError> {
        Ok(())
    }

    fn begin_device(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
    ) -> Result<Box<dyn PendingDevice>, AuthError> {
        if (provider, purpose) != (&OAuthProvider::Microsoft, TokenPurpose::Graph) {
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
            provider: provider.clone(),
            settings: None,
        })
        .unwrap();
    assert_eq!(
        events.try_recv().unwrap(),
        Event::DeviceCodeIssued {
            account: id,
            provider: provider.clone(),
            user_code: "WDJB-MJHT".into(),
            verification_uri: "https://login.example.test/device".into(),
            expires_at: CODE_EXPIRES_AT,
        }
    );
    assert_eq!(
        events.recv_blocking().unwrap(),
        Event::AuthorizationCompleted {
            account: id,
            provider: provider.clone()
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
        &Auth::OAuth2(provider),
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
    let expired = AuthError::new(AuthErrorKind::Expired, "expired_token");
    let wrong_person = Ok(DevicePoll::Approved(grant("someone-else@example.com")));
    for (polls, kind) in [
        (vec![pending(), Err(denied)], FailureKind::Unauthenticated),
        (vec![pending(), Err(expired)], FailureKind::CodeExpired),
        (vec![wrong_person], FailureKind::WrongAddress),
    ] {
        let (engine, events, _dropped) = device_engine(&fx, polls);
        engine
            .execute(Command::AuthorizeWithDeviceCode {
                account: id,
                provider: OAuthProvider::Microsoft,
                settings: None,
            })
            .unwrap();
        assert!(matches!(
            events.try_recv().unwrap(),
            Event::DeviceCodeIssued { .. }
        ));
        assert!(matches!(
            events.recv_blocking().unwrap(),
            Event::AuthorizationFailed { account, failure }
                if account == id && failure.kind == kind
        ));
        assert_eq!(fx.secrets.get(SecretSlot::OAuthRefresh(id)).unwrap(), None);
    }
}

/// Says when the sign-in it interrupts is over: the last holder of its
/// interrupter is the sign-in's thread.
struct Ended(mpsc::Sender<()>);

impl Interrupt for Ended {
    // The browser page stays open: its answer can still come.
    fn interrupt(&self) {}
}

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.send(()).ok();
    }
}

struct OpenPage {
    answer: mpsc::Receiver<Grant>,
    ended: Arc<Ended>,
}

impl PendingGrant for OpenPage {
    fn url(&self) -> &str {
        "https://accounts.example.test/authorize"
    }

    fn wait(&mut self, _: Duration) -> Result<Grant, AuthError> {
        self.answer
            .recv()
            .map_err(|_| AuthError::new(AuthErrorKind::Invalid, "the page was closed"))
    }

    fn complete(&mut self, _: &str) -> Result<Grant, AuthError> {
        Err(AuthError::new(AuthErrorKind::Invalid, "invalid redirect"))
    }

    fn is_open(&self) -> bool {
        true
    }

    fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::<Ended>::clone(&self.ended)
    }
}

/// Begins its one sign-in when the test lets it.
struct SlowStart {
    begun: mpsc::Sender<()>,
    proceed: Mutex<mpsc::Receiver<()>>,
    page: Mutex<Option<OpenPage>>,
}

impl Authorizer for SlowStart {
    fn begin(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        self.begun.send(()).unwrap();
        self.proceed.lock().unwrap().recv().unwrap();
        Ok(Box::new(self.page.lock().unwrap().take().unwrap()))
    }

    fn refresh(&self, _: &OAuthProvider, _: TokenPurpose, _: &str) -> Result<Refreshed, AuthError> {
        Err(AuthError::new(AuthErrorKind::Invalid, "no refresh"))
    }

    fn revoke(&self, _: &OAuthProvider, _: &str) -> Result<(), AuthError> {
        Ok(())
    }
}

#[test]
fn approving_a_cancelled_sign_in_does_not_replace_the_grant() {
    // Cancelled while the page is open, and before there is a page.
    for page_is_open in [true, false] {
        let fx = Fixture::new();
        let account = fx.account("ada@example.com").id;
        let slot = SecretSlot::OAuthRefresh(account);
        fx.secrets.set(slot, "microsoft\nearlier").unwrap();
        let (approve, answer) = mpsc::channel();
        let (ended, over) = mpsc::channel();
        let (begun, beginning) = mpsc::channel();
        let (go, proceed) = mpsc::channel();
        let mut services = fx.services();
        services.authorizer = Box::new(SlowStart {
            begun,
            proceed: Mutex::new(proceed),
            page: Mutex::new(Some(OpenPage {
                answer,
                ended: Arc::new(Ended(ended)),
            })),
        });
        let engine = Engine::new(services, manual_sync(10));
        let events = engine.subscribe();
        let cancel = || {
            engine
                .execute(Command::CancelAuthorization { account })
                .unwrap();
        };
        thread::scope(|scope| {
            let authorizing = scope.spawn(|| {
                engine.execute(Command::Authorize {
                    account,
                    provider: OAuthProvider::Microsoft,
                    settings: None,
                })
            });
            beginning.recv().unwrap();
            if !page_is_open {
                cancel();
            }
            go.send(()).unwrap();
            assert_eq!(authorizing.join().unwrap().is_ok(), page_is_open);
        });
        if page_is_open {
            assert!(matches!(
                events.try_recv().unwrap(),
                Event::AuthorizationRequested { .. }
            ));
            cancel();
        }
        approve.send(grant("ada@example.com")).ok();
        over.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(events.try_recv().is_err());
        assert_eq!(
            fx.secrets.get(slot).unwrap().as_deref(),
            Some("microsoft\nearlier")
        );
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
            settings: None,
        })
        .unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::Unsupported);
    // The provider is asked for the code the way the account's servers are.
    assert_eq!(fx.network.entered(), [id]);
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
            settings: None,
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
        _: &OAuthProvider,
        _: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        Err(AuthError::new(AuthErrorKind::Invalid, "no sign-in here"))
    }

    fn refresh(&self, _: &OAuthProvider, _: TokenPurpose, _: &str) -> Result<Refreshed, AuthError> {
        // What a provider says of a grant made before a scope was required.
        Err(AuthError::new(
            AuthErrorKind::Denied,
            "Google: the grant lacks the scope https://www.googleapis.com/auth/gmail.settings.basic",
        ))
    }

    fn revoke(&self, provider: &OAuthProvider, refresh_token: &str) -> Result<(), AuthError> {
        let shared = self.shared.lock().unwrap().upgrade();
        let storage_free = shared.is_some_and(|shared| {
            let (sender, receiver) = mpsc::channel();
            thread::spawn(move || {
                drop(shared.lock());
                sender.send(()).ok();
            });
            receiver.recv_timeout(Duration::from_secs(5)).is_ok()
        });
        self.revoked.lock().unwrap().push((
            provider.clone(),
            refresh_token.to_owned(),
            storage_free,
        ));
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
fn a_grant_is_given_back_through_the_accounts_network_scope() {
    let fx = Fixture::new();
    // Without settings it has no sync thread, which would enter it as well.
    let id = fx.account("ada@example.com").id;
    fx.secrets
        .set(SecretSlot::OAuthRefresh(id), "google\nrefresh-1")
        .unwrap();
    assert_eq!(remove(&fx, id, false).len(), 1);
    assert_eq!(fx.network.entered(), [id]);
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
fn an_account_that_went_over_to_a_password_gives_its_grant_back_too() {
    let fx = Fixture::new();
    let id = oauth_account(&fx, OAuthProvider::Yahoo, "yahoo\nrefresh-3");
    fx.storage
        .clone()
        .set_account_settings(id, &ServerSettings::Imap(imap_settings()))
        .unwrap();
    assert_eq!(
        remove(&fx, id, false),
        [(OAuthProvider::Yahoo, "refresh-3".to_owned(), true)]
    );
}

#[test]
fn only_a_readable_grant_is_revoked() {
    // A password account that never had a grant asks nothing.
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    fx.storage
        .clone()
        .set_account_settings(id, &ServerSettings::Imap(imap_settings()))
        .unwrap();
    assert!(remove(&fx, id, false).is_empty());

    // Neither does a grant in no format the engine wrote.
    for grant in ["no-provider-line", "unknown\nrefresh", "google\n"] {
        let fx = Fixture::new();
        let id = oauth_account(&fx, OAuthProvider::Google, grant);
        assert!(remove(&fx, id, false).is_empty(), "{grant:?}");
    }
}

/// A secret store that takes no secret while it is locked.
struct Lockable {
    kept: Box<dyn Secrets>,
    locked: Arc<AtomicBool>,
}

impl Secrets for Lockable {
    fn get(&self, slot: SecretSlot) -> Result<Option<String>, SecretsError> {
        self.kept.get(slot)
    }

    fn set(&self, slot: SecretSlot, value: &str) -> Result<(), SecretsError> {
        if self.locked.load(Ordering::SeqCst) {
            return Err(SecretsError::new("the keychain is locked"));
        }
        self.kept.set(slot, value)
    }

    fn delete(&self, slot: SecretSlot) -> Result<(), SecretsError> {
        self.kept.delete(slot)
    }
}

/// A provider whose refresh tokens work once: `refresh-1` is good for
/// `access-1` and `refresh-2`, and so on. Each access token lasts an hour.
struct Rotating {
    /// The number of the one refresh token that works.
    good: Mutex<i64>,
    revoked: Arc<Mutex<Vec<String>>>,
    /// Keeps each browser's loopback open.
    loopbacks: Mutex<Vec<mpsc::Sender<Grant>>>,
}

impl Authorizer for Rotating {
    fn begin(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        let (sender, loopback) = mpsc::channel();
        self.loopbacks.lock().unwrap().push(sender);
        Ok(Box::new(Browser {
            email: login_hint.unwrap_or_default().to_owned(),
            loopback,
            answered: false,
        }))
    }

    fn refresh(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        let mut good = self.good.lock().unwrap();
        let number = *good;
        if refresh_token != format!("refresh-{number}") {
            return Err(AuthError::new(AuthErrorKind::Denied, "invalid_grant"));
        }
        *good += 1;
        Ok(Refreshed {
            token: Token {
                access_token: format!("access-{number}"),
                expires_at: 1_764_547_200 + 3600 * number,
            },
            refresh_token: Some(format!("refresh-{}", number + 1)),
        })
    }

    fn revoke(&self, _: &OAuthProvider, refresh_token: &str) -> Result<(), AuthError> {
        self.revoked.lock().unwrap().push(refresh_token.to_owned());
        Ok(())
    }
}

/// An engine with a Google account that holds `refresh-1`, whose secret
/// store is locked; the lock, and what is revoked, come with it. The account
/// has no settings, so no worker asks for tokens besides the test.
fn locked_engine(fx: &Fixture) -> (Engine, AccountId, Arc<AtomicBool>, Arc<Mutex<Vec<String>>>) {
    let id = fx.account("ada@example.com").id;
    fx.secrets
        .set(SecretSlot::OAuthRefresh(id), "google\nrefresh-1")
        .unwrap();
    let locked = Arc::new(AtomicBool::new(true));
    let revoked = Arc::default();
    let mut services = fx.services();
    services.secrets = Box::new(Lockable {
        kept: services.secrets,
        locked: Arc::clone(&locked),
    });
    services.authorizer = Box::new(Rotating {
        good: Mutex::new(1),
        revoked: Arc::clone(&revoked),
        loopbacks: Mutex::default(),
    });
    let engine = Engine::new(services, manual_sync(10));
    (engine, id, locked, revoked)
}

fn assert_google_access(engine: &Engine, id: AccountId, expected: &str) {
    let auth = Auth::OAuth2(OAuthProvider::Google);
    let resolved = credentials::resolve(&engine.shared, id, &auth, None).unwrap();
    assert!(
        matches!(resolved.credential(), Credential::Bearer(token) if token == expected),
        "not {expected}"
    );
}

#[test]
fn a_rotated_grant_the_secret_store_refuses_is_used_and_saved_later() {
    let fx = Fixture::new();
    let (engine, id, locked, _) = locked_engine(&fx);
    let stored = || {
        fx.secrets
            .get(SecretSlot::OAuthRefresh(id))
            .unwrap()
            .unwrap()
    };
    assert_google_access(&engine, id, "access-1");
    assert_eq!(stored(), "google\nrefresh-1");
    // The next refresh uses the token the store does not have.
    fx.clock.set(fx.clock.now() + 3600);
    assert_google_access(&engine, id, "access-2");
    assert_eq!(stored(), "google\nrefresh-1");
    // Unlocked, the store gets it with the next token asked for, though that
    // one needs no refresh.
    locked.store(false, Ordering::SeqCst);
    assert_google_access(&engine, id, "access-2");
    assert_eq!(stored(), "google\nrefresh-3");
}

#[test]
fn removing_an_account_revokes_the_grant_the_secret_store_refused() {
    let fx = Fixture::new();
    let (engine, id, _locked, revoked) = locked_engine(&fx);
    assert_google_access(&engine, id, "access-1");
    engine.execute(Command::RemoveAccount { id }).unwrap();
    assert_eq!(*revoked.lock().unwrap(), ["refresh-2"]);
    assert_eq!(fx.secrets.get(SecretSlot::OAuthRefresh(id)).unwrap(), None);
}

#[test]
fn a_new_sign_in_replaces_the_grant_the_secret_store_refused() {
    let fx = Fixture::new();
    let (engine, id, locked, _) = locked_engine(&fx);
    assert_google_access(&engine, id, "access-1");
    locked.store(false, Ordering::SeqCst);
    engine
        .execute(Command::Authorize {
            account: id,
            provider: OAuthProvider::Google,
            settings: None,
        })
        .unwrap();
    engine
        .execute(Command::CompleteAuthorization {
            account: id,
            redirect_url: "app://callback?code=answer".into(),
        })
        .unwrap();
    assert_google_access(&engine, id, "initial-access");
    assert_eq!(
        fx.secrets
            .get(SecretSlot::OAuthRefresh(id))
            .unwrap()
            .as_deref(),
        Some("google\ninitial-refresh")
    );
}

#[test]
fn a_new_sign_in_finishes_the_sends_the_server_had_taken() {
    use crate::{Envelope, NewOutbox, OutboxPhase};
    use fluxmail_proto::{ComposeId, OutboxKind, OutboxState};

    let fx = Fixture::new();
    let id = oauth_account(&fx, OAuthProvider::Google, "google\nrefresh-1");
    let mut storage = fx.storage.clone();
    let mut stopped = |compose, phase| {
        let entry = storage
            .enqueue_outbox(NewOutbox {
                compose: ComposeId(compose),
                account: id,
                kind: OutboxKind::Send,
                phase,
                raw: b"Subject: Plans\r\n\r\nbody".to_vec(),
                envelope: Envelope::new("ada@example.com", vec!["bob@example.org".into()]),
                subject: "Plans".into(),
                to: Vec::new(),
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: None,
                queued_at: 0,
                schedule: None,
            })
            .unwrap();
        let failure = Failure::new(FailureKind::Unauthenticated, "sign in again");
        storage
            .set_outbox_state(entry.item.id, &OutboxState::Failed(failure))
            .unwrap();
        entry.item.id
    };
    let taken = stopped(1, OutboxPhase::Submitted);
    let unsent = stopped(2, OutboxPhase::Ready);
    let mut services = fx.services();
    services.authorizer = Box::new(Rotating {
        good: Mutex::new(1),
        revoked: Arc::default(),
        loopbacks: Mutex::default(),
    });
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    engine
        .execute(Command::Authorize {
            account: id,
            provider: OAuthProvider::Google,
            settings: None,
        })
        .unwrap();
    engine
        .execute(Command::CompleteAuthorization {
            account: id,
            redirect_url: "app://callback?code=answer".into(),
        })
        .unwrap();

    let items = loop {
        if let Event::OutboxChanged(items) = events.recv_blocking().unwrap() {
            break items;
        }
    };
    let state = |id| &items.iter().find(|item| item.id == id).unwrap().state;
    assert_eq!(*state(taken), OutboxState::Queued);
    // Nobody has this one: the person may have sent it some other way.
    assert!(matches!(state(unsent), OutboxState::Failed(_)));
}

#[test]
fn an_address_that_is_not_the_answer_leaves_the_sign_in_waiting() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let mut services = fx.services();
    services.authorizer = Box::new(CustomServer::default());
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    let authorize = || {
        engine
            .execute(Command::Authorize {
                account,
                provider: OAuthProvider::Google,
                settings: None,
            })
            .unwrap();
        assert!(matches!(
            events.try_recv().unwrap(),
            Event::AuthorizationRequested { .. }
        ));
    };
    let complete = |redirect_url: &str| {
        engine.execute(Command::CompleteAuthorization {
            account,
            redirect_url: redirect_url.to_owned(),
        })
    };
    authorize();
    let error = complete("app://callback?mangled").unwrap_err();
    assert_eq!(error.to_string(), "invalid redirect");
    assert!(events.try_recv().is_err());
    complete("app://callback?code=answer").unwrap();
    assert!(matches!(
        events.try_recv().unwrap(),
        Event::AuthorizationCompleted { .. }
    ));

    // An answer the provider then does not honour is the end of it.
    authorize();
    complete("app://callback?code=spent").unwrap_err();
    assert!(matches!(
        events.try_recv().unwrap(),
        Event::AuthorizationFailed { .. }
    ));
    let error = complete("app://callback?code=answer").unwrap_err();
    assert!(error.to_string().contains("no authorization is pending"));
}

/// A provider that redirects to one registered port, which one sign-in at a
/// time can listen on.
#[derive(Default)]
struct OnePort {
    taken: Arc<AtomicBool>,
    /// What each sign-in was for.
    purposes: Arc<Mutex<Vec<TokenPurpose>>>,
}

struct Listener {
    port: Arc<AtomicBool>,
    stopped: AtomicBool,
    wake: mpsc::Sender<()>,
}

impl Interrupt for Listener {
    fn interrupt(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.port.store(false, Ordering::SeqCst);
        self.wake.send(()).ok();
    }
}

struct Listening(Arc<Listener>, mpsc::Receiver<()>);

impl PendingGrant for Listening {
    fn url(&self) -> &str {
        "https://accounts.example.test/authorize"
    }

    fn wait(&mut self, timeout: Duration) -> Result<Grant, AuthError> {
        Err(match self.1.recv_timeout(timeout) {
            Ok(()) => AuthError::new(AuthErrorKind::Denied, "cancelled"),
            Err(_) => AuthError::new(AuthErrorKind::TimedOut, "waiting for browser"),
        })
    }

    fn complete(&mut self, _: &str) -> Result<Grant, AuthError> {
        Err(AuthError::new(AuthErrorKind::Invalid, "invalid redirect"))
    }

    fn is_open(&self) -> bool {
        !self.0.stopped.load(Ordering::SeqCst)
    }

    fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::<Listener>::clone(&self.0)
    }
}

impl Authorizer for OnePort {
    fn begin(
        &self,
        _: &OAuthProvider,
        purpose: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        self.purposes.lock().unwrap().push(purpose);
        if self.taken.swap(true, Ordering::SeqCst) {
            return Err(AuthError::new(
                AuthErrorKind::Unreachable,
                "the port is in use",
            ));
        }
        let (wake, woken) = mpsc::channel();
        let listener = Arc::new(Listener {
            port: Arc::clone(&self.taken),
            stopped: AtomicBool::new(false),
            wake,
        });
        Ok(Box::new(Listening(listener, woken)))
    }

    fn begin_device(
        &self,
        _: &OAuthProvider,
        purpose: TokenPurpose,
    ) -> Result<Box<dyn PendingDevice>, AuthError> {
        self.purposes.lock().unwrap().push(purpose);
        Err(AuthError::new(AuthErrorKind::Unsupported, "no device code"))
    }

    fn refresh(&self, _: &OAuthProvider, _: TokenPurpose, _: &str) -> Result<Refreshed, AuthError> {
        Err(AuthError::new(AuthErrorKind::Denied, "nothing was granted"))
    }

    fn revoke(&self, _: &OAuthProvider, _: &str) -> Result<(), AuthError> {
        Ok(())
    }
}

#[test]
fn a_new_sign_in_ends_the_one_under_way_before_it_begins() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let mut services = fx.services();
    services.authorizer = Box::new(OnePort::default());
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    for _ in 0..2 {
        engine
            .execute(Command::Authorize {
                account,
                provider: OAuthProvider::Yandex,
                settings: None,
            })
            .unwrap();
        let event = events.try_recv().unwrap();
        assert!(
            matches!(event, Event::AuthorizationRequested { .. }),
            "{event:?}"
        );
    }
}

#[test]
fn a_sign_in_asks_for_what_the_settings_it_is_for_need() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let authorizer = OnePort::default();
    let purposes = Arc::clone(&authorizer.purposes);
    let mut services = fx.services();
    services.authorizer = Box::new(authorizer);
    let engine = Engine::new(services, manual_sync(10));
    let provider = OAuthProvider::Microsoft;
    let mut imap = imap_settings();
    imap.auth = Auth::OAuth2(provider.clone());
    // The account has no settings yet: Graph, unless the client chose IMAP.
    for settings in [None, Some(ServerSettings::Imap(imap))] {
        engine
            .execute(Command::Authorize {
                account,
                provider: provider.clone(),
                settings: settings.clone(),
            })
            .unwrap();
        engine
            .execute(Command::AuthorizeWithDeviceCode {
                account,
                provider: provider.clone(),
                settings,
            })
            .unwrap_err();
    }
    assert_eq!(
        *purposes.lock().unwrap(),
        [
            TokenPurpose::Graph,
            TokenPurpose::Graph,
            TokenPurpose::Mail,
            TokenPurpose::Mail
        ]
    );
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
        &Auth::OAuth2(OAuthProvider::Google),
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
        assert_eq!(provider_of(provider_name(&provider)), Some(provider));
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
        engine
            .sign_in_target(id, &OAuthProvider::Google, None)
            .unwrap()
            .1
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

/// A provider of the person's own, registered with `client_id`.
fn custom(client_id: &str, secret: Option<&str>, sasl: OAuthSasl) -> CustomOAuth {
    CustomOAuth {
        issuer: Some("https://id.example.org".to_owned()),
        authorization_endpoint: "https://id.example.org/authorize".to_owned(),
        token_endpoint: "https://id.example.org/token".to_owned(),
        revocation_endpoint: Some("https://id.example.org/revoke".to_owned()),
        device_authorization_endpoint: None,
        userinfo_endpoint: None,
        client_id: client_id.to_owned(),
        client_secret: secret.map(str::to_owned),
        scopes: vec!["mail".to_owned(), "openid".to_owned(), "email".to_owned()],
        sasl,
        client_auth: OAuthClientAuth::Post,
        registration_endpoint: None,
        auth_methods_supported: Vec::new(),
        initial_access_token: None,
        private_key: None,
        private_key_id: None,
    }
}

/// An authorizer for custom providers: its browser answers at once, a
/// refresh rotates the token, and it knows one issuer.
#[derive(Default)]
struct CustomServer {
    /// The provider of each sign-in and refresh.
    seen: Arc<Mutex<Vec<(OAuthProvider, String)>>>,
    /// Keeps each browser's loopback open.
    loopbacks: Mutex<Vec<mpsc::Sender<Grant>>>,
    /// What the server answers the next registrations with.
    registrations: Mutex<VecDeque<Result<ClientRegistration, AuthError>>>,
    /// The provider of each registration asked for.
    registered: Arc<Mutex<Vec<CustomOAuth>>>,
}

impl Authorizer for CustomServer {
    fn begin(
        &self,
        provider: &OAuthProvider,
        _: TokenPurpose,
        login_hint: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        self.seen
            .lock()
            .unwrap()
            .push((provider.clone(), "begin".to_owned()));
        // The redirect never arrives by itself: the test completes the
        // sign-in with the address the host caught.
        let (sender, loopback) = mpsc::channel();
        self.loopbacks.lock().unwrap().push(sender);
        Ok(Box::new(Browser {
            email: login_hint.unwrap_or_default().to_owned(),
            loopback,
            answered: false,
        }))
    }

    fn refresh(
        &self,
        provider: &OAuthProvider,
        _: TokenPurpose,
        refresh_token: &str,
    ) -> Result<Refreshed, AuthError> {
        self.seen
            .lock()
            .unwrap()
            .push((provider.clone(), refresh_token.to_owned()));
        Ok(Refreshed {
            token: Token {
                access_token: "custom-access".into(),
                expires_at: i64::MAX,
            },
            refresh_token: Some("rotated".into()),
        })
    }

    fn revoke(&self, _: &OAuthProvider, _: &str) -> Result<(), AuthError> {
        Ok(())
    }

    fn register_client(&self, provider: &CustomOAuth) -> Result<ClientRegistration, AuthError> {
        self.registered.lock().unwrap().push(provider.clone());
        self.registrations
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Err(AuthError::new(
                    AuthErrorKind::Invalid,
                    "no scripted registration",
                ))
            })
    }

    fn discover(&self, issuer: &str) -> Result<CustomOAuth, AuthError> {
        if issuer == "id.example.org" {
            Ok(custom("", None, OAuthSasl::Auto))
        } else {
            Err(AuthError::new(
                AuthErrorKind::Unreachable,
                format!("{issuer} publishes no OAuth server metadata"),
            ))
        }
    }
}

#[test]
fn a_custom_providers_grant_keeps_its_client_secret_out_of_the_settings_and_events() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let server = CustomServer::default();
    let seen = Arc::clone(&server.seen);
    let mut services = fx.services();
    services.authorizer = Box::new(server);
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();

    let with_secret = custom("client-1", Some("s3cret"), OAuthSasl::OAuthBearer);
    let provider = OAuthProvider::Custom(Box::new(with_secret));
    engine
        .execute(Command::Authorize {
            account: id,
            provider: provider.clone(),
            settings: None,
        })
        .unwrap();
    // The sign-in got the secret, the event announcing it does not.
    assert_eq!(seen.lock().unwrap()[0].0, provider);
    let Event::AuthorizationRequested {
        provider: announced,
        ..
    } = events.try_recv().unwrap()
    else {
        panic!("not an authorization request");
    };
    assert_eq!(announced, *provider.without_secret());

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
            provider: provider.without_secret().into_owned(),
        }
    );
    // The grant is in the secret store whole, secret included.
    let saved = fx
        .secrets
        .get(SecretSlot::OAuthRefresh(id))
        .unwrap()
        .unwrap();
    assert!(saved.starts_with("custom\ninitial-refresh\n"), "{saved}");
    assert!(saved.contains("s3cret"), "{saved}");

    // The account's settings name the provider without it; refreshing uses
    // the grant's, and presents the token as the settings say.
    let settings_provider = provider.without_secret().into_owned();
    let auth = Auth::OAuth2(settings_provider.clone());
    let secret = credentials::resolve(&engine.shared, id, &auth, None).unwrap();
    assert!(matches!(
        secret.credential(),
        Credential::OAuth {
            token: "initial-access",
            sasl: OAuthSasl::OAuthBearer
        }
    ));
    fx.clock.set(fx.clock.now() + 86_400 * 365 * 10);
    let secret = credentials::resolve(&engine.shared, id, &auth, None).unwrap();
    assert!(matches!(
        secret.credential(),
        Credential::OAuth {
            token: "custom-access",
            sasl: OAuthSasl::OAuthBearer
        }
    ));
    let (refreshed_with, refresh_token) = seen.lock().unwrap().last().unwrap().clone();
    assert_eq!(refreshed_with, provider);
    assert_eq!(refresh_token, "initial-refresh");
    let saved = fx
        .secrets
        .get(SecretSlot::OAuthRefresh(id))
        .unwrap()
        .unwrap();
    assert!(saved.starts_with("custom\nrotated\n"), "{saved}");
    assert!(saved.contains("s3cret"), "{saved}");
}

#[test]
fn the_mechanism_in_the_settings_decides_how_a_custom_token_is_presented() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let kept = custom("client-1", Some("s3cret"), OAuthSasl::Auto);
    fx.secrets
        .set(
            SecretSlot::OAuthRefresh(id),
            &format!(
                "custom\nrefresh-1\n{}",
                serde_json::to_string(&kept).unwrap()
            ),
        )
        .unwrap();
    let mut services = fx.services();
    services.authorizer = Box::new(CustomServer::default());
    let engine = Engine::new(services, manual_sync(10));
    let presented = |sasl| {
        let settings = custom("client-1", None, sasl);
        let auth = Auth::OAuth2(OAuthProvider::Custom(Box::new(settings)));
        let secret = credentials::resolve(&engine.shared, id, &auth, None).unwrap();
        match secret.credential() {
            Credential::OAuth { sasl, .. } => Some(sasl),
            Credential::Bearer(_) => None,
            other => panic!("{other:?}"),
        }
    };
    // `Auto` is a plain bearer credential: each protocol picks its own order.
    assert_eq!(presented(OAuthSasl::Auto), None);
    assert_eq!(presented(OAuthSasl::XOAuth2), Some(OAuthSasl::XOAuth2));
    assert_eq!(
        presented(OAuthSasl::OAuthBearer),
        Some(OAuthSasl::OAuthBearer)
    );
}

#[test]
fn a_grant_of_another_client_or_server_is_not_used_for_a_custom_provider() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let kept = custom("client-1", None, OAuthSasl::Auto);
    fx.secrets
        .set(
            SecretSlot::OAuthRefresh(id),
            &format!(
                "custom\nrefresh-1\n{}",
                serde_json::to_string(&kept).unwrap()
            ),
        )
        .unwrap();
    let server = CustomServer::default();
    let seen = Arc::clone(&server.seen);
    let mut services = fx.services();
    services.authorizer = Box::new(server);
    let engine = Engine::new(services, manual_sync(10));
    let mut other_server = custom("client-1", None, OAuthSasl::Auto);
    other_server.token_endpoint = "https://other.example.net/token".to_owned();
    for other in [custom("client-2", None, OAuthSasl::Auto), other_server] {
        let auth = Auth::OAuth2(OAuthProvider::Custom(Box::new(other)));
        let error = credentials::resolve(&engine.shared, id, &auth, None)
            .err()
            .unwrap();
        assert!(
            matches!(error, crate::Error::Auth(ref error) if error.kind == AuthErrorKind::Denied),
            "{error}"
        );
    }
    // Neither a built-in provider.
    let auth = Auth::OAuth2(OAuthProvider::Google);
    assert!(credentials::resolve(&engine.shared, id, &auth, None).is_err());
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn removing_a_custom_provider_account_gives_the_grant_back_to_its_own_server() {
    let fx = Fixture::new();
    let kept = custom("client-1", Some("s3cret"), OAuthSasl::Auto);
    let grant = format!(
        "custom\nrefresh-1\n{}",
        serde_json::to_string(&kept).unwrap()
    );
    let provider = OAuthProvider::Custom(Box::new(kept));
    let id = oauth_account(&fx, provider.without_secret().into_owned(), &grant);
    assert_eq!(
        remove(&fx, id, false),
        [(provider, "refresh-1".to_owned(), true)]
    );
}

#[test]
fn an_issuer_is_looked_up_through_the_authorizer() {
    let fx = Fixture::new();
    let mut services = fx.services();
    services.authorizer = Box::new(CustomServer::default());
    let engine = Engine::new(services, manual_sync(10));
    let found = engine
        .query(Query::DiscoverOAuth {
            issuer: "id.example.org".to_owned(),
        })
        .unwrap();
    assert_eq!(
        found,
        Response::DiscoverOAuth(custom("", None, OAuthSasl::Auto))
    );
    let error = engine
        .query(Query::DiscoverOAuth {
            issuer: "nowhere.example.org".to_owned(),
        })
        .unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::Unavailable);

    // An authorizer that cannot look up servers says so.
    let engine = Engine::new(fx.services(), manual_sync(10));
    let error = engine
        .query(Query::DiscoverOAuth {
            issuer: "id.example.org".to_owned(),
        })
        .unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::Unsupported);
}

// --- dynamic client registration ---

/// A custom provider with no client that its server registers clients for.
fn registrable() -> CustomOAuth {
    CustomOAuth {
        registration_endpoint: Some("https://id.example.org/register".to_owned()),
        initial_access_token: Some("iat-secret".to_owned()),
        ..custom("", None, OAuthSasl::Auto)
    }
}

fn registration(id: &str, secret: Option<&str>, expires_at: Option<i64>) -> ClientRegistration {
    ClientRegistration {
        client_id: id.to_owned(),
        client_secret: secret.map(str::to_owned),
        client_auth: OAuthClientAuth::Basic,
        secret_expires_at: expires_at,
    }
}

/// An account whose settings name `provider` (without its secrets, as stored).
fn custom_account(fx: &Fixture, provider: &CustomOAuth) -> AccountId {
    let provider = OAuthProvider::Custom(Box::new(provider.clone()));
    oauth_account_without_grant(fx, provider.without_secret().into_owned())
}

fn oauth_account_without_grant(fx: &Fixture, provider: OAuthProvider) -> AccountId {
    let id = fx.account("ada@example.com").id;
    let mut settings = imap_settings();
    settings.auth = Auth::OAuth2(provider);
    fx.storage
        .clone()
        .set_account_settings(id, &ServerSettings::Imap(settings))
        .unwrap();
    id
}

/// The custom provider in the settings of account `id`.
fn settings_provider(fx: &Fixture, id: AccountId) -> CustomOAuth {
    let Some(ServerSettings::Imap(imap)) =
        fx.storage.clone().account(id).unwrap().unwrap().settings
    else {
        panic!("not an IMAP account");
    };
    let Auth::OAuth2(OAuthProvider::Custom(custom)) = imap.auth else {
        panic!("not a custom provider");
    };
    *custom
}

/// The providers sign-ins began with.
fn begun_with(seen: &Mutex<Vec<(OAuthProvider, String)>>) -> Vec<CustomOAuth> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(_, what)| what == "begin")
        .map(|(provider, _)| match provider {
            OAuthProvider::Custom(custom) => (**custom).clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn a_provider_without_a_client_is_registered_once_and_the_client_is_reused() {
    let fx = Fixture::new();
    let configured = registrable();
    let id = custom_account(&fx, &configured);
    let server = CustomServer::default();
    server
        .registrations
        .lock()
        .unwrap()
        .push_back(Ok(registration("dyn-1", Some("dyn-secret"), None)));
    let (seen, registered) = (Arc::clone(&server.seen), Arc::clone(&server.registered));
    let mut services = fx.services();
    services.authorizer = Box::new(server);
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();
    let provider = OAuthProvider::Custom(Box::new(configured.clone()));

    engine
        .execute(Command::Authorize {
            account: id,
            provider: provider.clone(),
            settings: None,
        })
        .unwrap();
    // The server was asked once, with the registration token; the sign-in
    // got the client and not the token.
    let asked = registered.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].initial_access_token.as_deref(), Some("iat-secret"));
    let first = begun_with(&seen).remove(0);
    assert_eq!(first.client_id, "dyn-1");
    assert_eq!(first.client_secret.as_deref(), Some("dyn-secret"));
    assert_eq!(first.client_auth, OAuthClientAuth::Basic);
    assert_eq!(first.initial_access_token, None);

    // The client is kept in the secret store, its id in the settings, and
    // the announcement names it without the secret.
    let kept = fx
        .secrets
        .get(SecretSlot::OAuthClient(id))
        .unwrap()
        .unwrap();
    assert!(
        kept.contains("dyn-1") && kept.contains("dyn-secret"),
        "{kept}"
    );
    let remembered = settings_provider(&fx, id);
    assert_eq!(remembered.client_id, "dyn-1");
    assert_eq!(remembered.client_auth, OAuthClientAuth::Basic);
    assert!(!remembered.holds_secret());
    let announced = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::AuthorizationRequested { provider, .. } => Some(provider),
            _ => None,
        })
        .unwrap();
    let OAuthProvider::Custom(announced) = announced else {
        panic!("not a custom provider");
    };
    assert_eq!(announced.client_id, "dyn-1");
    assert!(!announced.holds_secret());

    engine
        .execute(Command::CompleteAuthorization {
            account: id,
            redirect_url: "app://callback?code=answer".into(),
        })
        .unwrap();
    let saved = fx
        .secrets
        .get(SecretSlot::OAuthRefresh(id))
        .unwrap()
        .unwrap();
    assert!(
        saved.contains("dyn-1") && saved.contains("dyn-secret"),
        "{saved}"
    );
    assert!(!saved.contains("iat-secret"), "{saved}");

    // Signing in again, with the settings' provider (the id, no secret) or
    // with none that names a client, registers nothing: the stored client
    // gives its secret back.
    for provider in [
        OAuthProvider::Custom(Box::new(settings_provider(&fx, id))),
        provider,
    ] {
        engine
            .execute(Command::Authorize {
                account: id,
                provider,
                settings: None,
            })
            .unwrap();
    }
    assert_eq!(registered.lock().unwrap().len(), 1);
    let again = begun_with(&seen);
    assert_eq!(again.len(), 3);
    for sent in &again[1..] {
        assert_eq!(sent.client_id, "dyn-1");
        assert_eq!(sent.client_secret.as_deref(), Some("dyn-secret"));
    }
}

#[test]
fn a_failed_registration_fails_the_sign_in_and_keeps_nothing() {
    let fx = Fixture::new();
    let configured = registrable();
    let id = custom_account(&fx, &configured);
    let server = CustomServer::default();
    server
        .registrations
        .lock()
        .unwrap()
        .push_back(Err(AuthError::new(
            AuthErrorKind::Invalid,
            "invalid_redirect_uri: loopback redirects are not allowed",
        )));
    let seen = Arc::clone(&server.seen);
    let mut services = fx.services();
    services.authorizer = Box::new(server);
    let engine = Engine::new(services, manual_sync(10));
    let events = engine.subscribe();

    let error = engine
        .execute(Command::Authorize {
            account: id,
            provider: OAuthProvider::Custom(Box::new(configured)),
            settings: None,
        })
        .unwrap_err();
    let failure = Failure::from(error);
    assert_eq!(failure.kind, FailureKind::InvalidInput);
    assert!(
        failure.message.contains("invalid_redirect_uri"),
        "{failure:?}"
    );
    let announced = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::AuthorizationFailed { failure, .. } => Some(failure),
            _ => None,
        })
        .unwrap();
    assert_eq!(announced.kind, FailureKind::InvalidInput);
    assert!(begun_with(&seen).is_empty());
    assert_eq!(fx.secrets.get(SecretSlot::OAuthClient(id)).unwrap(), None);
    assert_eq!(settings_provider(&fx, id).client_id, "");
}

#[test]
fn a_client_whose_secret_expired_is_registered_again() {
    let fx = Fixture::new();
    let configured = registrable();
    let id = custom_account(&fx, &configured);
    let server = CustomServer::default();
    {
        let mut script = server.registrations.lock().unwrap();
        let now = fx.clock.now();
        script.push_back(Ok(registration("dyn-1", Some("old"), Some(now + 100))));
        script.push_back(Ok(registration("dyn-2", Some("new"), None)));
    }
    let (seen, registered) = (Arc::clone(&server.seen), Arc::clone(&server.registered));
    let mut services = fx.services();
    services.authorizer = Box::new(server);
    let engine = Engine::new(services, manual_sync(10));
    let authorize = |provider: CustomOAuth| {
        engine
            .execute(Command::Authorize {
                account: id,
                provider: OAuthProvider::Custom(Box::new(provider)),
                settings: None,
            })
            .unwrap();
    };
    authorize(configured.clone());
    assert_eq!(settings_provider(&fx, id).client_id, "dyn-1");

    // Before it runs out the client is as good as ever.
    authorize(settings_provider(&fx, id));
    assert_eq!(registered.lock().unwrap().len(), 1);

    fx.clock.set(fx.clock.now() + 200);
    authorize(settings_provider(&fx, id));
    assert_eq!(registered.lock().unwrap().len(), 2);
    let last = begun_with(&seen).pop().unwrap();
    assert_eq!(last.client_id, "dyn-2");
    assert_eq!(last.client_secret.as_deref(), Some("new"));
    assert_eq!(settings_provider(&fx, id).client_id, "dyn-2");
}

#[test]
fn a_client_the_person_registered_is_never_replaced_by_a_dynamic_one() {
    let fx = Fixture::new();
    let own = CustomOAuth {
        client_id: "own-client".to_owned(),
        ..registrable()
    };
    let signing = CustomOAuth {
        client_auth: OAuthClientAuth::PrivateKeyJwt,
        private_key: Some("key".to_owned()),
        ..registrable()
    };
    let id = custom_account(&fx, &own);
    let server = CustomServer::default();
    let (seen, registered) = (Arc::clone(&server.seen), Arc::clone(&server.registered));
    let mut services = fx.services();
    services.authorizer = Box::new(server);
    let engine = Engine::new(services, manual_sync(10));
    for provider in [own, signing] {
        engine
            .execute(Command::Authorize {
                account: id,
                provider: OAuthProvider::Custom(Box::new(provider)),
                settings: None,
            })
            .unwrap();
    }
    assert!(registered.lock().unwrap().is_empty());
    let sent = begun_with(&seen);
    assert_eq!(sent[0].client_id, "own-client");
    // A client that signs with a key is the person's too, and the engine
    // does not keep the registration token.
    assert_eq!(sent[1].client_id, "");
    assert_eq!(sent[1].private_key.as_deref(), Some("key"));
    assert!(sent.iter().all(|sent| sent.initial_access_token.is_none()));
}

#[test]
fn removing_an_account_forgets_its_registered_client() {
    let fx = Fixture::new();
    let configured = registrable();
    let id = custom_account(&fx, &configured);
    let server = CustomServer::default();
    server
        .registrations
        .lock()
        .unwrap()
        .push_back(Ok(registration("dyn-1", None, None)));
    let mut services = fx.services();
    services.authorizer = Box::new(server);
    let engine = Engine::new(services, manual_sync(10));
    engine
        .execute(Command::Authorize {
            account: id,
            provider: OAuthProvider::Custom(Box::new(configured)),
            settings: None,
        })
        .unwrap();
    assert!(
        fx.secrets
            .get(SecretSlot::OAuthClient(id))
            .unwrap()
            .is_some()
    );
    engine.execute(Command::RemoveAccount { id }).unwrap();
    assert_eq!(fx.secrets.get(SecretSlot::OAuthClient(id)).unwrap(), None);
}

#[test]
fn a_private_key_stays_in_the_secret_store_with_the_grant_and_signs_the_refresh() {
    let fx = Fixture::new();
    let signing = CustomOAuth {
        client_id: "key-client".to_owned(),
        client_auth: OAuthClientAuth::PrivateKeyJwt,
        private_key: Some("-----BEGIN PRIVATE KEY-----".to_owned()),
        private_key_id: Some("kid-1".to_owned()),
        ..custom("", None, OAuthSasl::Auto)
    };
    let id = custom_account(&fx, &signing);
    let server = CustomServer::default();
    let seen = Arc::clone(&server.seen);
    let mut services = fx.services();
    services.authorizer = Box::new(server);
    let engine = Engine::new(services, manual_sync(10));
    let provider = OAuthProvider::Custom(Box::new(signing));
    engine
        .execute(Command::Authorize {
            account: id,
            provider: provider.clone(),
            settings: None,
        })
        .unwrap();
    engine
        .execute(Command::CompleteAuthorization {
            account: id,
            redirect_url: "app://callback?code=answer".into(),
        })
        .unwrap();
    let saved = fx
        .secrets
        .get(SecretSlot::OAuthRefresh(id))
        .unwrap()
        .unwrap();
    assert!(saved.contains("BEGIN PRIVATE KEY"), "{saved}");
    let settings = settings_provider(&fx, id);
    assert!(!settings.holds_secret());
    assert_eq!(settings.private_key_id.as_deref(), Some("kid-1"));
    assert_eq!(settings.client_auth, OAuthClientAuth::PrivateKeyJwt);

    // A refresh gets the key back from the grant, not from the settings.
    fx.clock.set(fx.clock.now() + 86_400 * 365 * 10);
    let auth = Auth::OAuth2(OAuthProvider::Custom(Box::new(settings)));
    credentials::resolve(&engine.shared, id, &auth, None).unwrap();
    let (refreshed_with, _) = seen.lock().unwrap().last().unwrap().clone();
    let OAuthProvider::Custom(refreshed_with) = refreshed_with else {
        panic!("not a custom provider");
    };
    assert_eq!(
        refreshed_with.private_key.as_deref(),
        Some("-----BEGIN PRIVATE KEY-----")
    );
}
