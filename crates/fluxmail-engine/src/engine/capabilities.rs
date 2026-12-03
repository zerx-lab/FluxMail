//! What sending through an account accepts ([`Query::SubmissionCapabilities`]):
//! what the engine saw of the account's server the last time a session opened.
//!
//! Nothing here touches the network. An SMTP server tells what it offers
//! when a session opens, which happens when the engine sends mail, so an
//! account that never sent one has been observed by nobody and answers with
//! [`SubmissionCapabilities::observed_at`] `None`. A store (JMAP, Gmail,
//! Graph) tells with every sync.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use fluxmail_proto::{AccountId, HoldLimit, ServerSettings, SubmissionCapabilities};

use super::Engine;
use crate::{Error, FutureRelease, StoreFeatures, SubmissionFeatures};

/// How long, in seconds, what was seen of an SMTP server counts for refusing
/// mail before it is sent.
const KNOWN_FOR: i64 = 86_400;

/// What a server offered when a session opened.
#[derive(Debug, Clone, Copy)]
enum Seen {
    Smtp(SubmissionFeatures),
    Store(StoreFeatures),
}

/// What the engine last saw of each account's way of sending, and when, in
/// Unix seconds.
#[derive(Default)]
pub(crate) struct Cache(Mutex<HashMap<AccountId, (Seen, i64)>>);

impl Cache {
    /// Keeps what the account's SMTP submission server offered at `at`.
    pub(crate) fn smtp(&self, account: AccountId, features: SubmissionFeatures, at: i64) {
        self.put(account, Seen::Smtp(features), at);
    }

    /// Keeps what the account's store server offered at `at`.
    pub(crate) fn store(&self, account: AccountId, features: StoreFeatures, at: i64) {
        self.put(account, Seen::Store(features), at);
    }

    /// What the account's SMTP submission server offered, when the engine
    /// saw it at most a day before `now`: a server may change what it
    /// offers, and an old sighting must not refuse mail for good.
    pub(crate) fn smtp_features(&self, account: AccountId, now: i64) -> Option<SubmissionFeatures> {
        match self.get(account) {
            Some((Seen::Smtp(features), at)) if now.saturating_sub(at) <= KNOWN_FOR => {
                Some(features)
            }
            _ => None,
        }
    }

    /// What the account's store server offered the last time the engine saw
    /// it, however long ago: a server keeps what it offers until its
    /// settings change, and a sighting is forgotten then.
    pub(crate) fn store_features(&self, account: AccountId) -> Option<StoreFeatures> {
        match self.get(account) {
            Some((Seen::Store(features), _)) => Some(features),
            _ => None,
        }
    }

    /// Forgets what was seen: the account's servers changed or it is gone.
    pub(crate) fn forget(&self, account: AccountId) {
        self.entries().remove(&account);
    }

    fn put(&self, account: AccountId, seen: Seen, at: i64) {
        self.entries().insert(account, (seen, at));
    }

    fn get(&self, account: AccountId) -> Option<(Seen, i64)> {
        self.entries().get(&account).copied()
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<AccountId, (Seen, i64)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Engine {
    /// What sending through the account accepts, as far as the engine has
    /// seen it.
    pub(super) fn submission_capabilities(
        &self,
        account: AccountId,
    ) -> Result<SubmissionCapabilities, Error> {
        let settings = self
            .shared
            .lock()?
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
            .settings
            .ok_or(Error::AccountNotConfigured(account))?;
        Ok(capabilities(
            &settings,
            self.shared.submissions.get(account),
        ))
    }
}

/// The answer for an account with `settings`, from what was `seen` of its
/// server, if anything. A server seen under other settings counts for
/// nothing.
fn capabilities(settings: &ServerSettings, seen: Option<(Seen, i64)>) -> SubmissionCapabilities {
    if settings.smtp().is_some() {
        return match seen {
            Some((Seen::Smtp(features), at)) => from_smtp(&features, at),
            _ => from_smtp(&SubmissionFeatures::default(), None),
        };
    }
    match seen {
        Some((Seen::Store(features), at)) => from_store(settings, &features, Some(at)),
        _ => from_store(settings, &StoreFeatures::default(), None),
    }
}

fn from_smtp(features: &SubmissionFeatures, at: impl Into<Option<i64>>) -> SubmissionCapabilities {
    SubmissionCapabilities {
        max_size: features.max_size,
        dsn: features.dsn,
        require_tls: features.require_tls,
        future_release: features.future_release.map(hold_limit),
        priority: features.priority,
        utf8: features.eight_bit_mime && features.smtp_utf8,
        max_recipients: features.max_recipients,
        deliver_by: features.deliver_by,
        enhanced_status_codes: features.enhanced_status_codes,
        observed_at: at.into(),
    }
}

fn hold_limit(release: FutureRelease) -> HoldLimit {
    HoldLimit {
        max_interval: release.max_interval,
        max_until: release.max_until,
    }
}

/// What a store carries: its messages go as JSON or an upload, so text and
/// addresses may be any UTF-8. Graph and Gmail refuse DSN and REQUIRETLS (see
/// the checks of `check_delivery_options`); a JMAP server decides about DSN
/// when it takes the submission, and is asked.
fn from_store(
    settings: &ServerSettings,
    features: &StoreFeatures,
    observed_at: Option<i64>,
) -> SubmissionCapabilities {
    SubmissionCapabilities {
        max_size: features.max_upload,
        dsn: matches!(settings, ServerSettings::Jmap(_)),
        require_tls: false,
        // A store that states no limit holds for as long as asked: both
        // bounds are the largest values.
        future_release: features.deferred_send.then_some(features.hold_limit.map_or(
            HoldLimit {
                max_interval: u32::MAX,
                max_until: i64::MAX,
            },
            hold_limit,
        )),
        priority: false,
        utf8: true,
        max_recipients: None,
        deliver_by: None,
        enhanced_status_codes: false,
        observed_at,
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{Endpoint, Pop3Retention, Pop3Settings, Security};

    use super::*;

    fn pop3() -> ServerSettings {
        let endpoint = Endpoint {
            host: "mail.example.com".to_owned(),
            port: 995,
            security: Security::Tls,
        };
        ServerSettings::Pop3(Pop3Settings {
            incoming: endpoint.clone(),
            outgoing: endpoint,
            username: "ada".to_owned(),
            auth: fluxmail_proto::Auth::Password,
            retention: Pop3Retention::Keep,
            sieve: None,
        })
    }

    #[test]
    fn an_smtp_account_nobody_connected_to_says_it_was_not_observed() {
        let answer = capabilities(&pop3(), None);
        assert_eq!(answer.observed_at, None);
        assert_eq!(answer.max_size, None);
        assert!(!answer.dsn && !answer.require_tls && answer.future_release.is_none());
    }

    #[test]
    fn what_the_smtp_server_offered_is_what_the_account_accepts() {
        let features = SubmissionFeatures {
            max_size: Some(10_000_000),
            eight_bit_mime: true,
            smtp_utf8: true,
            dsn: true,
            require_tls: true,
            priority: true,
            max_recipients: Some(100),
            future_release: Some(FutureRelease {
                max_interval: 86_400,
                max_until: 1_800_000_000,
            }),
            deliver_by: Some(60),
            enhanced_status_codes: true,
            ..SubmissionFeatures::default()
        };
        let answer = capabilities(&pop3(), Some((Seen::Smtp(features), 1_700_000_000)));
        assert_eq!(
            answer,
            SubmissionCapabilities {
                max_size: Some(10_000_000),
                dsn: true,
                require_tls: true,
                future_release: Some(HoldLimit {
                    max_interval: 86_400,
                    max_until: 1_800_000_000,
                }),
                deliver_by: Some(60),
                enhanced_status_codes: true,
                priority: true,
                utf8: true,
                max_recipients: Some(100),
                observed_at: Some(1_700_000_000),
            }
        );
    }

    #[test]
    fn eight_bit_mail_without_smtputf8_is_no_utf8() {
        let features = SubmissionFeatures {
            eight_bit_mime: true,
            ..SubmissionFeatures::default()
        };
        let answer = capabilities(&pop3(), Some((Seen::Smtp(features), 5)));
        assert!(!answer.utf8);
    }

    #[test]
    fn a_store_answers_from_its_features_and_a_server_seen_under_other_settings_counts_for_nothing()
    {
        let features = StoreFeatures {
            max_upload: Some(35_000_000),
            deferred_send: true,
            ..StoreFeatures::default()
        };
        let answer = capabilities(
            &ServerSettings::Graph(fluxmail_proto::GraphSettings::default()),
            Some((Seen::Store(features), 42)),
        );
        assert_eq!(answer.max_size, Some(35_000_000));
        assert!(answer.future_release.is_some());
        assert!(!answer.dsn && !answer.require_tls && answer.utf8);
        assert_eq!(answer.observed_at, Some(42));

        // What an SMTP session saw says nothing of a store, nor the reverse.
        let stale = capabilities(
            &ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
            Some((Seen::Smtp(SubmissionFeatures::default()), 42)),
        );
        assert_eq!(stale.observed_at, None);
        let stale = capabilities(&pop3(), Some((Seen::Store(features), 42)));
        assert_eq!(stale.observed_at, None);
    }

    #[test]
    fn a_store_that_states_how_far_ahead_it_holds_is_asked_no_more_than_that() {
        let jmap = ServerSettings::Jmap(fluxmail_proto::JmapSettings {
            session_url: "https://mail.example.com/jmap".to_owned(),
            username: "ada@example.com".to_owned(),
            auth: fluxmail_proto::Auth::Password,
            account_id: None,
        });
        let held = StoreFeatures {
            deferred_send: true,
            hold_limit: Some(FutureRelease {
                max_interval: 86_400,
                max_until: 2_000_000_000,
            }),
            ..StoreFeatures::default()
        };
        let answer = capabilities(&jmap, Some((Seen::Store(held), 7)));
        assert_eq!(
            answer.future_release,
            Some(HoldLimit {
                max_interval: 86_400,
                max_until: 2_000_000_000,
            })
        );
        // A store that holds with no stated limit holds as long as asked; one
        // that does not hold offers nothing.
        let unlimited = StoreFeatures {
            deferred_send: true,
            ..StoreFeatures::default()
        };
        assert_eq!(
            capabilities(&jmap, Some((Seen::Store(unlimited), 7))).future_release,
            Some(HoldLimit {
                max_interval: u32::MAX,
                max_until: i64::MAX,
            })
        );
        let none = capabilities(&jmap, Some((Seen::Store(StoreFeatures::default()), 7)));
        assert_eq!(none.future_release, None);
    }

    #[test]
    fn forgetting_an_account_leaves_the_others() {
        let cache = Cache::default();
        cache.smtp(AccountId::new(1), SubmissionFeatures::default(), 10);
        cache.store(AccountId::new(2), StoreFeatures::default(), 11);
        cache.forget(AccountId::new(1));
        assert!(cache.get(AccountId::new(1)).is_none());
        assert_eq!(cache.get(AccountId::new(2)).map(|(_, at)| at), Some(11));
    }

    #[test]
    fn what_was_seen_of_an_smtp_server_counts_for_a_day() {
        let cache = Cache::default();
        cache.smtp(AccountId::new(1), SubmissionFeatures::default(), 1_000);
        cache.store(AccountId::new(2), StoreFeatures::default(), 1_000);
        assert!(
            cache
                .smtp_features(AccountId::new(1), 1_000 + 86_400)
                .is_some()
        );
        assert!(
            cache
                .smtp_features(AccountId::new(1), 1_000 + 86_401)
                .is_none()
        );
        // A store, and an account nobody has seen, are no SMTP server.
        assert!(cache.smtp_features(AccountId::new(2), 1_000).is_none());
        assert!(cache.smtp_features(AccountId::new(3), 1_000).is_none());
    }
}
