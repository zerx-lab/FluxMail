//! Keeps the installed app on the newest version. It checks shortly after
//! launch and then every [`CHECK_EVERY`], and downloads and unpacks a newer
//! version in the background, saying nothing until that version is ready.
//! The first time it is, a notice offers to restart; from then on the title
//! bar, the palette and the macOS app menu do. What the person asked for
//! ([`Updates::check`]) is always answered with a notice.
//!
//! A ready version lies unpacked beside the app, so putting it in place is a
//! few renames: when the person restarts to update, or as the app quits
//! while updates are automatic. [`Residency`](super::Residency) owns both
//! ways out, and asks first about messages they would lose.

use std::{path::PathBuf, rc::Rc, time::Duration};

use nsh_core::{element::desktop::restart, prelude::*};

use super::{News, NewsAction, NewsTone, Notifications, Preferences};
use crate::{backend::BoxFuture, ui};

/// Where a person downloads a version by hand.
pub(crate) const RELEASES_URL: &str = "https://cnb.cool/zerx-lab/FluxMail/-/releases/latest";

/// Launching is busy enough without a check.
const FIRST_CHECK: Duration = Duration::from_secs(15);
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// How soon a failed automatic check is tried again.
const RETRY: Duration = Duration::from_secs(10 * 60);

/// A version newer than the one running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Release {
    pub(crate) version: String,
    /// What changed.
    pub(crate) notes: Option<String>,
    pub(crate) url: String,
    /// `None` when `url` is a page rather than an archive.
    pub(crate) sha256: Option<String>,
    pub(crate) size: Option<u64>,
}

/// Why an update could not go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateFailure {
    /// No packaged app to replace.
    Unavailable,
    Config(String),
    Network(String),
    Manifest(String),
    Download(String),
    Install(String),
    Storage(String),
}

impl UpdateFailure {
    /// The step that failed and why, in the language shown.
    pub(crate) fn text(&self) -> String {
        let (key, detail) = match self {
            Self::Unavailable => return nsh_core::t!("update.unsupported"),
            Self::Config(detail) => ("update.error.config", detail),
            Self::Network(detail) => ("update.error.network", detail),
            Self::Manifest(detail) => ("update.error.manifest", detail),
            Self::Download(detail) => ("update.error.download", detail),
            Self::Install(detail) => ("update.error.install", detail),
            Self::Storage(detail) => ("update.error.storage", detail),
        };
        format!("{}\n{detail}", nsh_core::t!(key))
    }
}

/// What this run can do about a newer version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Support {
    /// Not a packaged app (a development run, a phone).
    None,
    /// A packaged app the person cannot replace (a system package): it can
    /// only say that there is a newer one.
    ReadOnly,
    Full,
}

/// Puts an unpacked version in the installed one's place. Dropping it
/// removes what was unpacked.
pub(crate) type Swap = Box<dyn FnOnce() -> Result<(), UpdateFailure>>;

/// Where versions come from.
pub(crate) trait UpdateSource {
    fn support(&self) -> BoxFuture<Support>;
    /// The newest version, when it is newer than the one running.
    fn check(&self) -> BoxFuture<Result<Option<Release>, UpdateFailure>>;
    /// The verified archive of `release`; `progress` hears the bytes so far.
    fn download(
        &self,
        release: Release,
        progress: Box<dyn Fn(u64)>,
    ) -> BoxFuture<Result<PathBuf, UpdateFailure>>;
    /// Unpacks and checks `archive` beside the app.
    fn stage(&self, archive: PathBuf) -> BoxFuture<Result<Swap, UpdateFailure>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateStatus {
    /// Nothing newer is known.
    Idle,
    Checking,
    Downloading {
        version: String,
        percent: Option<u8>,
    },
    Preparing {
        version: String,
    },
    /// Newer, but not this app's to install ([`Support::ReadOnly`]).
    Available(Release),
    /// [`Updates::ready`] waits for a restart.
    Ready,
    Failed(UpdateFailure),
}

impl UpdateStatus {
    pub(crate) fn busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Preparing { .. }
        )
    }
}

/// A `Copy` handle to the app's self-update. The app shell starts it and
/// [`provide_context`]s it; the rest of the app reaches it through
/// [`Residency::updates`](super::Residency::updates).
#[derive(Clone, Copy)]
pub(crate) struct Updates {
    owner: Owner,
    source: Stored<Rc<dyn UpdateSource>>,
    prefs: Preferences,
    notifications: Notifications,
    support: Signal<Support>,
    status: Signal<UpdateStatus>,
    /// The version a restart brings. It stays while a later check runs, so
    /// what offers the restart does not come and go with every check.
    ready: Signal<Option<Release>>,
    swap: Stored<Option<Swap>>,
    /// When a check last got an answer, in Unix seconds.
    checked: Signal<Option<i64>>,
    /// The person waits for the check under way.
    asked: Stored<bool>,
    /// The version the "Update ready" notice named.
    announced: Stored<Option<String>>,
}

impl Updates {
    pub(crate) fn start(
        source: Rc<dyn UpdateSource>,
        prefs: Preferences,
        notifications: Notifications,
    ) -> Self {
        let updates = Self {
            owner: Owner::current(),
            source: stored(Rc::clone(&source)),
            prefs,
            notifications,
            support: signal(Support::None),
            status: signal(UpdateStatus::Idle),
            ready: signal(None),
            swap: stored(None),
            checked: signal(None),
            asked: stored(false),
            announced: stored(None),
        };
        spawn(async move {
            let support = source.support().await;
            updates.support.set(support);
            if support != Support::Full {
                return;
            }
            timer(FIRST_CHECK).await;
            loop {
                if updates.automatic() {
                    updates.round().await;
                }
                let failed = updates
                    .status
                    .with_untracked(|status| matches!(status, UpdateStatus::Failed(_)));
                timer(if failed { RETRY } else { CHECK_EVERY }).await;
            }
        });
        updates
    }

    pub(crate) fn support(self) -> Support {
        self.support.get()
    }

    pub(crate) fn status(self) -> UpdateStatus {
        self.status.get()
    }

    /// The version a restart brings, when there is one (tracked).
    pub(crate) fn ready(self) -> Option<Release> {
        self.ready.get()
    }

    /// When a check last got an answer (tracked).
    pub(crate) fn checked(self) -> Option<i64> {
        self.checked.get()
    }

    fn automatic(self) -> bool {
        untracked(|| self.prefs.auto_update())
    }

    /// Turns automatic updates on or off. Turning them on looks at once,
    /// unless a version is ready already.
    pub(crate) fn set_automatic(self, on: bool) {
        self.prefs.set_auto_update(on);
        if on && self.ready.with_untracked(Option::is_none) {
            self.owner.run(|| spawn(self.round()));
        }
    }

    /// Checks because the person asked, and answers with a notice once it is
    /// known where the update stands.
    pub(crate) fn check(self) {
        if self.support.get_untracked() == Support::None {
            self.answer(&UpdateStatus::Failed(UpdateFailure::Unavailable));
            return;
        }
        if let Some(release) = self.ready.get_untracked() {
            self.announce(&release);
            return;
        }
        self.asked.replace(true);
        self.owner.run(|| spawn(self.round()));
    }

    /// One check, and the download it leads to. One runs at a time.
    async fn round(self) {
        if self.status.with_untracked(UpdateStatus::busy) {
            return;
        }
        self.status.set(UpdateStatus::Checking);
        let next = match self.advance().await {
            Ok(next) => next,
            Err(failure) => {
                log::warn!("updates: {failure:?}");
                // What an earlier check made ready can still be installed.
                if self.ready.with_untracked(Option::is_some) {
                    UpdateStatus::Ready
                } else {
                    UpdateStatus::Failed(failure)
                }
            }
        };
        self.status.set(next.clone());
        let asked = self.asked.replace(false);
        match self.ready.get_untracked() {
            Some(release) => {
                let known = self
                    .announced
                    .with(|announced| announced.as_ref() == Some(&release.version));
                if asked || !known {
                    self.announce(&release);
                }
            }
            None if asked => self.answer(&next),
            None => {}
        }
    }

    async fn advance(self) -> Result<UpdateStatus, UpdateFailure> {
        let source = self.source.get();
        let found = source.check().await?;
        self.checked.set(ui::now_seconds());
        let Some(release) = found else {
            // A version that was withdrawn must not be installed any more.
            self.swap.replace(None);
            self.ready.set(None);
            return Ok(UpdateStatus::Idle);
        };
        if self
            .ready
            .with_untracked(|ready| ready.as_ref() == Some(&release))
        {
            return Ok(UpdateStatus::Ready);
        }
        if self.support.get_untracked() == Support::ReadOnly {
            return Ok(UpdateStatus::Available(release));
        }
        let version = release.version.clone();
        let downloading = move |percent| UpdateStatus::Downloading {
            version: version.clone(),
            percent,
        };
        self.status.set(downloading(None));
        let size = release.size;
        let progress = move |received: u64| {
            let percent = size
                .and_then(|size| received.saturating_mul(100).checked_div(size))
                .and_then(|percent| u8::try_from(percent.min(100)).ok());
            let next = downloading(percent);
            if self.status.with_untracked(|status| *status != next) {
                self.status.set(next);
            }
        };
        let archive = source.download(release.clone(), Box::new(progress)).await?;
        self.status.set(UpdateStatus::Preparing {
            version: release.version.clone(),
        });
        let swap = source.stage(archive).await?;
        self.swap.replace(Some(swap));
        self.ready.set(Some(release));
        Ok(UpdateStatus::Ready)
    }

    fn announce(self, release: &Release) {
        self.announced.replace(Some(release.version.clone()));
        let version = release.version.as_str();
        let detail = if self.automatic() {
            nsh_core::t!("update.toast.on_quit", version = version)
        } else {
            nsh_core::t!("update.toast.restart", version = version)
        };
        self.notifications.tell(News {
            tone: NewsTone::Info,
            title: nsh_core::t!("update.toast.ready").into(),
            detail: detail.into(),
            action: Some(NewsAction::RestartToUpdate),
        });
    }

    /// Says where a check the person asked for left things.
    fn answer(self, status: &UpdateStatus) {
        let news = match status {
            UpdateStatus::Failed(UpdateFailure::Unavailable) => News {
                tone: NewsTone::Info,
                title: nsh_core::t!("update.toast.unsupported").into(),
                detail: nsh_core::t!("update.unsupported").into(),
                action: None,
            },
            UpdateStatus::Failed(failure) => News {
                tone: NewsTone::Failed,
                title: nsh_core::t!("update.toast.failed").into(),
                detail: failure.text().into(),
                action: None,
            },
            UpdateStatus::Available(release) => News {
                tone: NewsTone::Info,
                title: nsh_core::t!("update.toast.available").into(),
                detail: nsh_core::t!("update.available", version = release.version).into(),
                action: Some(NewsAction::OpenReleases),
            },
            UpdateStatus::Idle => News {
                tone: NewsTone::Info,
                title: nsh_core::t!("update.toast.up_to_date").into(),
                detail: this_build().into(),
                action: None,
            },
            UpdateStatus::Checking
            | UpdateStatus::Downloading { .. }
            | UpdateStatus::Preparing { .. }
            | UpdateStatus::Ready => return,
        };
        self.notifications.tell(news);
    }

    /// The app is about to quit: a ready version takes its place, unless the
    /// person installs updates by hand.
    pub(super) fn install_on_quit(self) {
        if !self.automatic() {
            return;
        }
        if let Some(swap) = self.swap.replace(None)
            && let Err(failure) = swap()
        {
            log::warn!("updates: not installed on quit: {failure:?}");
        }
    }

    /// Puts the ready version in place and starts it. The app stays, and
    /// says why, when that fails.
    pub(super) fn install_and_restart(self) {
        let Some(swap) = self.swap.replace(None) else {
            return;
        };
        match swap() {
            Ok(()) => restart(),
            Err(failure) => {
                log::warn!("updates: not installed: {failure:?}");
                self.notifications.tell(News {
                    tone: NewsTone::Failed,
                    title: nsh_core::t!("update.toast.install_failed").into(),
                    detail: failure.text().into(),
                    action: None,
                });
                batch(|| {
                    self.ready.set(None);
                    self.status.set(UpdateStatus::Failed(failure));
                });
            }
        }
    }
}

/// The version and build that run, as `1.2.0 (34)`.
pub(crate) fn this_build() -> String {
    let info = app_info();
    let version = info
        .as_ref()
        .and_then(|info| info.version.clone())
        .or_else(|| {
            let manifest: serde_json::Value =
                serde_json::from_str(include_str!("../../nsh.json")).ok()?;
            Some(manifest.get("version")?.as_str()?.to_owned())
        })
        .unwrap_or_default();
    match info.and_then(|info| info.build) {
        Some(build) => format!("{version} ({build})"),
        None => version,
    }
}
