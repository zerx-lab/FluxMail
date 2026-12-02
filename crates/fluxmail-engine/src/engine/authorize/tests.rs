use super::{AuthError, AuthErrorKind, Grant, Token, TokenPurpose};
use crate::driver::credentials;
use crate::testing::{Fixture, manual_sync};
use crate::{
    Authorizer, Clock, Credential, Engine, Interrupt, PendingGrant, Refreshed, SecretSlot, Secrets,
};
use fluxmail_proto::{Auth, Command, Event, Failure, FailureKind, OAuthProvider};
use std::sync::{Arc, Mutex, mpsc};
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
