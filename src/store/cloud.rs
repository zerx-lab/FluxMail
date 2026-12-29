//! FluxMail's own service: the account a person can have with it, and the
//! anonymous count of installs. Mail never goes through it.
//!
//! Only a build that knows a service ([`CLOUD_URL`]) has either. The
//! report and the account know nothing of each other: the report carries a
//! random number made for it alone, which is forgotten when the person turns
//! the report off. The account can also carry the settings from one device
//! to another ([`sync`]).

use std::{rc::Rc, time::Duration};

use nsh_core::{prelude::*, storage::Storage};
use serde::{Deserialize, Serialize};

use fluxmail_proto::Bytes;

use super::{Preferences, Store, this_version, try_use_store};
use crate::{backend::BoxFuture, ui};

mod sync;

pub(crate) use sync::SharedCopy;
use sync::Sharing;

/// The service this build was made for, set when it is packaged.
const PACKAGED_URL: Option<&str> = match option_env!("FLUXMAIL_CLOUD_URL") {
    // CI passes a variable that is not set as an empty one.
    Some(url) if url.is_empty() => None,
    url => url,
};

/// Whether this is a development build that uses the service on this
/// machine. It shares its data and keychain with an installed FluxMail, so
/// what it keeps of the service has names of its own.
pub(crate) const LOCAL_CLOUD: bool = cfg!(debug_assertions) && PACKAGED_URL.is_none();

/// Where the service answers, without a trailing slash. A release build that
/// was given none has none.
pub(crate) const CLOUD_URL: Option<&str> = if LOCAL_CLOUD {
    Some("http://127.0.0.1:8090")
} else {
    PACKAGED_URL
};

/// The storage key of [`Install`] (JSON).
const INSTALL_KEY: &str = if LOCAL_CLOUD {
    "fluxmail.install.local"
} else {
    "fluxmail.install"
};
/// Launching is busy enough without a report.
const FIRST_REPORT: Duration = Duration::from_secs(30);
/// How often it is checked whether the day's report is due.
const REPORT_EVERY: Duration = Duration::from_secs(60 * 60);
/// The service counts days in UTC+8.
const DAY_OFFSET: i64 = 8 * 60 * 60;

/// What one report says, all of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Usage {
    pub(crate) install_id: String,
    pub(crate) platform: &'static str,
    pub(crate) arch: &'static str,
    pub(crate) app_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    SignIn,
    Register,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Credentials {
    pub(crate) email: String,
    pub(crate) password: String,
}

/// The account this device is signed in to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CloudAccount {
    pub(crate) id: String,
    pub(crate) email: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloudFailure {
    Unreachable,
    /// Wrong credentials.
    Refused,
    /// The address has an account already.
    Taken,
    /// Not an address, or too short a password.
    Invalid,
    /// The current password is wrong, or the new one too short.
    Password,
    /// The current password is wrong, or the new address is none.
    Email,
    TooMany,
    /// The service no longer knows this device.
    SignedOut,
    Keychain,
    /// The settings are more than the service keeps.
    TooLarge,
    /// The shared settings were deleted on another device.
    Deleted,
    /// A newer version of the app wrote the shared settings.
    TooNew,
    /// The settings of this device could not be read or changed.
    Local,
}

impl CloudFailure {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Unreachable => "cloud.error.unreachable",
            Self::Refused => "cloud.error.refused",
            Self::Taken => "cloud.error.taken",
            Self::Invalid => "cloud.error.invalid",
            Self::Password => "cloud.error.password",
            Self::Email => "cloud.error.email",
            Self::TooMany => "cloud.error.too_many",
            Self::SignedOut => "cloud.error.signed_out",
            Self::Keychain => "cloud.error.keychain",
            Self::TooLarge => "cloud.error.too_large",
            Self::Deleted => "cloud.error.deleted",
            Self::TooNew => "cloud.error.too_new",
            Self::Local => "cloud.error.local",
        }
    }
}

/// The service, and where this device keeps its sign-in.
pub(crate) trait CloudSource {
    fn report(&self, usage: Usage) -> BoxFuture<Result<(), CloudFailure>>;
    /// The account this device is signed in to, if any.
    fn account(&self) -> BoxFuture<Result<Option<CloudAccount>, CloudFailure>>;
    /// Signs this device in, to a new account or one there is.
    fn enter(&self, entry: Entry, credentials: Credentials) -> BoxFuture<Result<(), CloudFailure>>;
    fn sign_out(&self) -> BoxFuture<Result<(), CloudFailure>>;
    fn change_password(&self, current: String, next: String)
    -> BoxFuture<Result<(), CloudFailure>>;
    fn change_email(&self, password: String, email: String) -> BoxFuture<Result<(), CloudFailure>>;
    /// The shared settings, without their content when `known` is their
    /// revision.
    fn settings(&self, known: Option<String>) -> BoxFuture<Result<SharedCopy, CloudFailure>>;
    /// Replaces the shared settings and returns their new revision; `None`,
    /// and nothing changes, when `base` is not their revision any more.
    fn set_settings(
        &self,
        base: Option<String>,
        data: Bytes,
    ) -> BoxFuture<Result<Option<String>, CloudFailure>>;
    fn delete_settings(&self) -> BoxFuture<Result<(), CloudFailure>>;
}

/// This copy of the app in the statistics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Install {
    id: String,
    /// The last day a report arrived.
    reported: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Standing {
    /// Not looked up yet: reading the keychain can prompt, so it waits until
    /// the person opens the account's settings.
    Unknown,
    SignedOut,
    SignedIn(CloudAccount),
    Failed(CloudFailure),
}

/// A `Copy` handle to the service. The app shell starts it and
/// [`provide_context`]s it.
#[derive(Clone, Copy)]
pub(crate) struct Cloud {
    owner: Owner,
    source: Stored<Rc<dyn CloudSource>>,
    prefs: Preferences,
    standing: Signal<Standing>,
    busy: Signal<bool>,
    /// The mail whose settings can be shared.
    store: Option<Store>,
    sharing: Signal<Sharing>,
    sharing_failure: Signal<Option<CloudFailure>>,
    syncing: Signal<bool>,
    /// Something changed during a round that it may have missed.
    sync_again: Stored<bool>,
}

impl Cloud {
    pub(crate) fn start(source: Rc<dyn CloudSource>, prefs: Preferences) -> Self {
        let cloud = Self {
            owner: Owner::current(),
            source: stored(source),
            prefs,
            standing: signal(Standing::Unknown),
            busy: signal(false),
            store: try_use_store(),
            sharing: signal(Sharing::load()),
            sharing_failure: signal(None),
            syncing: signal(false),
            sync_again: stored(false),
        };
        cloud.keep_sharing();
        spawn(async move {
            timer(FIRST_REPORT).await;
            loop {
                cloud.report().await;
                timer(REPORT_EVERY).await;
            }
        });
        cloud
    }

    /// Who is signed in (tracked).
    pub(crate) fn standing(self) -> Standing {
        self.standing.get()
    }

    /// Whether a request of the person's is under way (tracked).
    pub(crate) fn busy(self) -> bool {
        self.busy.get()
    }

    pub(crate) fn reports_usage(self) -> bool {
        self.prefs.usage_report()
    }

    /// Turning the report off also forgets this install's number.
    pub(crate) fn set_reports_usage(self, on: bool) {
        self.prefs.set_usage_report(on);
        if !on {
            Storage::remove_item(INSTALL_KEY);
        }
    }

    /// Finds out who is signed in, unless that is known.
    pub(crate) fn look(self) {
        let known = self.standing.with_untracked(|standing| {
            matches!(standing, Standing::SignedOut | Standing::SignedIn(_))
        });
        if !known {
            self.act(async { Ok(()) }, |_| {});
        }
    }

    pub(crate) fn enter(
        self,
        entry: Entry,
        credentials: Credentials,
        done: impl FnOnce(Result<(), CloudFailure>) + 'static,
    ) {
        self.act(self.source.get().enter(entry, credentials), done);
    }

    pub(crate) fn sign_out(self, done: impl FnOnce(Result<(), CloudFailure>) + 'static) {
        self.act(self.source.get().sign_out(), move |result| {
            if result.is_ok() {
                self.sharing_of("");
            }
            done(result);
        });
    }

    pub(crate) fn change_password(
        self,
        current: String,
        next: String,
        done: impl FnOnce(Result<(), CloudFailure>) + 'static,
    ) {
        self.act(self.source.get().change_password(current, next), done);
    }

    pub(crate) fn change_email(
        self,
        password: String,
        email: String,
        done: impl FnOnce(Result<(), CloudFailure>) + 'static,
    ) {
        self.act(self.source.get().change_email(password, email), done);
    }

    /// Does `work`, then looks at who is signed in. One runs at a time.
    fn act(
        self,
        work: impl Future<Output = Result<(), CloudFailure>> + 'static,
        done: impl FnOnce(Result<(), CloudFailure>) + 'static,
    ) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.owner.run(|| {
            spawn(async move {
                let result = work.await;
                // What was refused changed nothing.
                if matches!(result, Ok(()) | Err(CloudFailure::SignedOut)) {
                    let standing = match self.source.get().account().await {
                        Ok(Some(account)) => {
                            self.sharing_of(&account.id);
                            Standing::SignedIn(account)
                        }
                        Ok(None) => Standing::SignedOut,
                        Err(failure) => Standing::Failed(failure),
                    };
                    self.standing.set(standing);
                }
                self.busy.set(false);
                done(result);
            });
        });
    }

    /// Sends the day's report unless it was sent, or the person wants none.
    async fn report(self) {
        let Some(now) = ui::now_seconds() else {
            return;
        };
        let day = now.saturating_add(DAY_OFFSET).div_euclid(24 * 60 * 60);
        if !untracked(|| self.reports_usage()) {
            return;
        }
        let mut install = Storage::get_item(INSTALL_KEY)
            .and_then(|json| serde_json::from_str::<Install>(&json).ok())
            .unwrap_or_else(|| Install {
                id: uuid::Uuid::new_v4().to_string(),
                reported: None,
            });
        if install.reported == Some(day) {
            return;
        }
        // Kept before it is sent, or a lost answer would count twice.
        if !save(&install) {
            return;
        }
        let usage = Usage {
            install_id: install.id.clone(),
            platform: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            app_version: this_version(),
        };
        match self.source.get().report(usage).await {
            // Turned off meanwhile: the number stays forgotten.
            Ok(()) if untracked(|| self.reports_usage()) => {
                install.reported = Some(day);
                save(&install);
            }
            Ok(()) => {}
            Err(failure) => log::debug!("usage report: {failure:?}"),
        }
    }
}

fn save(install: &Install) -> bool {
    let saved = serde_json::to_string(install)
        .map_err(|error| error.to_string())
        .and_then(|json| {
            Storage::set_item(INSTALL_KEY, json).map_err(|error| format!("{error:?}"))
        });
    if let Err(error) = &saved {
        log::warn!("usage report: not saved: {error}");
    }
    saved.is_ok()
}
