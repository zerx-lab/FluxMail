use super::{Pending, Resend, Worker};
use crate::driver::{Between, Driver, Reply, Request, Scope, Serve};
use crate::shared::{Ctx, Shared, Signals};
use crate::testing::{Fixture, imap_settings, manual_sync};
use crate::{
    AuthError, AuthErrorKind, Authorizer, Error, PendingGrant, Refreshed, RemoteError,
    RemoteErrorKind, SecretSlot, Secrets, Storage, Token, TokenPurpose,
};
use fluxmail_proto::{
    AccountId, Auth, MailboxRole, OAuthProvider, Quota, QuotaResource, ServerSettings,
};
use std::sync::{Arc, mpsc};

struct Expired;

impl Serve for Expired {
    fn serve(&mut self, _: &Ctx<'_>, _: &Request) -> Result<Reply, Error> {
        Err(RemoteError::new(RemoteErrorKind::Rejected, "session token expired").into())
    }
}

impl Driver for Expired {
    fn sync(&mut self, ctx: &Ctx<'_>, _: &Scope, _: &mut Between<'_>) -> Result<(), Error> {
        self.serve(ctx, &Request::Quota).map(drop)
    }

    fn listener(&self) -> Option<crate::driver::Listen> {
        None
    }

    fn hang_up(&mut self) {}
}

struct Provider;

impl Authorizer for Provider {
    fn begin(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        Err(AuthError::new(
            AuthErrorKind::NotConfigured,
            "no interactive sign-in",
        ))
    }

    fn refresh(
        &self,
        provider: &OAuthProvider,
        purpose: TokenPurpose,
        refresh: &str,
    ) -> Result<Refreshed, AuthError> {
        if (provider, purpose) != (&OAuthProvider::Google, TokenPurpose::Mail) {
            return Err(AuthError::new(
                AuthErrorKind::Invalid,
                "expected a Google mail refresh",
            ));
        }
        let token = match refresh {
            "initial" => "expired",
            "after-first-refresh" => "fresh",
            _ => return Err(AuthError::new(AuthErrorKind::Denied, "unexpected refresh")),
        };
        Ok(Refreshed {
            token: Token {
                access_token: token.into(),
                expires_at: i64::MAX,
            },
            refresh_token: Some(
                if refresh == "initial" {
                    "after-first-refresh"
                } else {
                    "after-second-refresh"
                }
                .into(),
            ),
        })
    }

    fn revoke(&self, _: &OAuthProvider, _: &str) -> Result<(), AuthError> {
        Err(AuthError::new(
            AuthErrorKind::Invalid,
            "no account is removed here",
        ))
    }
}

/// A Google account whose cached access token is `expired`, on a server
/// that takes only `accepted`, and the quota it reports.
fn with_a_cached_token(accepted: &str) -> (Fixture, AccountId, Arc<Shared>, Quota) {
    let fx = Fixture::new();
    let account = fx.account("user@example.com").id;
    let mut settings = imap_settings();
    settings.auth = Auth::OAuth2(OAuthProvider::Google);
    fx.storage
        .clone()
        .set_account_settings(account, &ServerSettings::Imap(settings))
        .unwrap();
    fx.secrets
        .set(SecretSlot::OAuthRefresh(account), "google\ninitial")
        .unwrap();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.offer(|features| features.quota = true);
    let quota = Quota {
        root: "account".into(),
        resource: QuotaResource::Messages,
        used: 3,
        limit: Some(50),
    };
    fx.server.set_quotas(vec![quota.clone()]);
    fx.server.set_bearer(accepted);
    let mut services = fx.services();
    services.authorizer = Box::new(Provider);
    let shared = Arc::new(Shared::new(services, manual_sync(10)));
    crate::engine::authorize::resolve_token(
        &shared,
        account,
        &OAuthProvider::Google,
        TokenPurpose::Mail,
    )
    .unwrap();
    (fx, account, shared, quota)
}

/// What a worker that has `driver` answers to a request for the quotas.
fn ask_quota(
    shared: &Arc<Shared>,
    account: AccountId,
    driver: Option<Box<dyn Driver>>,
) -> Result<Vec<Quota>, Error> {
    let signals = Arc::new(Signals::default());
    let (_send, inbox) = mpsc::channel();
    let mut worker = Worker {
        ctx: Ctx {
            shared,
            account,
            signals: &signals,
        },
        shared,
        signals: &signals,
        inbox: &inbox,
        driver: driver.map(|live| super::test_connection(shared, account, live)),
        pending: Pending::default(),
        rounds: 0,
        failed: false,
        failures: 0,
        transient_limits: 0,
        next_poll: None,
        next_inbox_poll: None,
        quota_retry: None,
        resend: Resend::default(),
        refetch: Resend::default(),
        refiling: crate::engine::senders::Refiling::default(),
        listener: None,
        index_due: false,
    };
    worker.answer(&Request::Quota)?.quotas()
}

#[test]
fn a_rejected_live_oauth_read_evicts_the_cached_token_and_reconnects_once() {
    let (fx, account, shared, quota) = with_a_cached_token("fresh");

    let answer = ask_quota(&shared, account, Some(Box::new(Expired)));

    assert_eq!(answer.unwrap(), [quota]);
    assert_eq!(fx.server.connects(), 1);
}

#[test]
fn a_login_rejected_with_the_cached_token_is_tried_again_with_a_new_one() {
    let (fx, account, shared, quota) = with_a_cached_token("fresh");

    let answer = ask_quota(&shared, account, None);

    assert_eq!(answer.unwrap(), [quota]);
    assert_eq!(fx.server.connects(), 2);
}

#[test]
fn a_login_rejected_with_a_new_token_as_well_is_not_tried_a_third_time() {
    let (fx, account, shared, _) = with_a_cached_token("another");

    let error = ask_quota(&shared, account, None).unwrap_err();

    assert!(
        matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Rejected),
        "{error:?}"
    );
    assert_eq!(fx.server.connects(), 2);
}
