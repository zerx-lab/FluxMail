//! Sharing the settings between the person's devices through the FluxMail
//! account, when they ask for it. The engine merges
//! ([`Query::MergeSettings`]); this decides when, carries the copy back and
//! forth, and keeps what the person chose for each mail account.

use std::time::Duration;

use fluxmail_proto::{
    Bytes, Command, EmailAddress, Event, Failure, FailureKind, Query, Response, SettingsApplied,
    SettingsMerge,
};
use nsh_core::{prelude::*, storage::Storage};
use serde::{Deserialize, Serialize};

use super::{Cloud, CloudFailure, Standing};
use crate::{
    store::{
        Load, Store,
        gmail::{Either, race},
    },
    ui,
};

/// The storage key of [`Sharing`] (JSON).
const SHARING_KEY: &str = if super::LOCAL_CLOUD {
    "fluxmail.sharing.local"
} else {
    "fluxmail.sharing"
};
/// The engine opens and the first mail arrives before the first round.
const FIRST_ROUND: Duration = Duration::from_secs(15);
const ROUND_EVERY: Duration = Duration::from_secs(5 * 60);
/// How often another device may get in between within one round.
const TRIES: usize = 3;
/// How long the engine may take to say what it applied.
const APPLYING: Duration = Duration::from_secs(60);

/// The copy as the service has it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SharedCopy {
    /// `None` when the service has no copy.
    pub(crate) revision: Option<String>,
    /// `None` also when it is the one that was known.
    pub(crate) data: Option<Bytes>,
}

/// What this device remembers between rounds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Sharing {
    /// The FluxMail account it belongs to.
    account: String,
    on: bool,
    /// The copy last merged.
    revision: Option<String>,
    state: Option<Bytes>,
    /// Accounts of this device that are not shared.
    left_out: Vec<EmailAddress>,
    /// Accounts the next round takes out of the copy.
    remove: Vec<EmailAddress>,
    /// Accounts the next round adds to this device.
    add: Vec<EmailAddress>,
    /// Accounts of the copy that this device does not have.
    offered: Vec<EmailAddress>,
    /// The last round could not apply or share everything.
    unfinished: bool,
    /// When the last round ended well.
    synced: Option<i64>,
}

impl Sharing {
    pub(super) fn load() -> Self {
        Storage::get_item(SHARING_KEY)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    /// No longer sharing, with the choice of accounts kept.
    fn stop(&mut self) {
        *self = Self {
            account: std::mem::take(&mut self.account),
            left_out: std::mem::take(&mut self.left_out),
            ..Self::default()
        };
    }
}

impl Cloud {
    /// Whether this device can share settings at all.
    pub(crate) fn can_share(self) -> bool {
        self.store.is_some()
    }

    /// Whether the settings are shared (tracked).
    pub(crate) fn shares(self) -> bool {
        self.sharing.with(|sharing| sharing.on)
    }

    pub(crate) fn set_shares(self, on: bool) {
        self.sharing_failure.set(None);
        self.change_sharing(|sharing| {
            sharing.stop();
            sharing.on = on;
        });
        self.sync_now();
    }

    /// Whether an account of this device is shared (tracked).
    pub(crate) fn shares_account(self, address: &EmailAddress) -> bool {
        self.sharing
            .with(|sharing| !sharing.left_out.contains(address))
    }

    /// Shares an account, or stops and takes it out of the copy.
    pub(crate) fn set_shares_account(self, address: &EmailAddress, on: bool) {
        self.change_sharing(|sharing| {
            sharing.left_out.retain(|other| other != address);
            sharing.remove.retain(|other| other != address);
            if !on {
                sharing.left_out.push(address.clone());
                sharing.remove.push(address.clone());
            }
        });
        self.sync_now();
    }

    /// Whether the service keeps the account signed in for all devices
    /// (tracked).
    pub(crate) fn holds(self, address: &EmailAddress) -> bool {
        self.held.with(|held| {
            held.iter()
                .any(|other| other.eq_ignore_ascii_case(address.as_str()))
        })
    }

    /// Whether the service keeps any account signed in (tracked).
    pub(crate) fn holds_any(self) -> bool {
        self.held.with(|held| !held.is_empty())
    }

    /// Learns which mailboxes the service keeps signed in. A new one may be
    /// what an account of this device is waiting for.
    pub(super) async fn look_at_mailboxes(self) {
        let held = match self.source.get().mailboxes().await {
            Ok(held) => held,
            Err(failure) => {
                log::debug!("shared sign-ins: {failure:?}");
                return;
            }
        };
        if self.held.with_untracked(|known| *known == held) {
            return;
        }
        self.held.set(held);
        if self.sharing.with_untracked(|sharing| sharing.on)
            && let Some(store) = self.store
            && let Err(failure) = store.send_raw(Command::Sync { account: None }).await
        {
            log::debug!(
                "shared sign-ins: accounts not tried again: {:?}",
                failure.kind
            );
        }
    }

    /// Tells the service's side of the engine which sign-ins are shared.
    fn share_mailboxes(self) {
        self.sharing.with_untracked(|sharing| {
            self.source
                .get()
                .share_mailboxes(sharing.on.then_some(sharing.left_out.as_slice()));
        });
    }

    /// Accounts that another device shares and this one lacks (tracked).
    pub(crate) fn offered(self) -> Vec<EmailAddress> {
        self.sharing.with(|sharing| sharing.offered.clone())
    }

    /// Adds an [`offered`](Self::offered) account to this device. Its
    /// password is still the person's to enter, as is a sign-in the service
    /// does not keep.
    pub(crate) fn take_offered(self, address: &EmailAddress) {
        self.change_sharing(|sharing| {
            sharing.left_out.retain(|other| other != address);
            sharing.remove.retain(|other| other != address);
            sharing.add.push(address.clone());
        });
        self.sync_now();
    }

    /// Takes an [`offered`](Self::offered) account out of the copy.
    pub(crate) fn drop_offered(self, address: &EmailAddress) {
        self.change_sharing(|sharing| {
            sharing.add.retain(|other| other != address);
            sharing.remove.push(address.clone());
        });
        self.sync_now();
    }

    /// Whether a round is under way (tracked).
    pub(crate) fn syncing(self) -> bool {
        self.syncing.get()
    }

    /// Why the last round failed (tracked).
    pub(crate) fn sharing_failure(self) -> Option<CloudFailure> {
        self.sharing_failure.get()
    }

    /// When the settings were last merged (tracked).
    pub(crate) fn synced(self) -> Option<i64> {
        self.sharing.with(|sharing| sharing.synced)
    }

    /// Deletes the copy, which ends the sharing on every device.
    pub(crate) fn delete_copy(self) {
        if self.syncing.get_untracked() {
            return;
        }
        self.syncing.set(true);
        self.owner.run(|| {
            spawn(async move {
                let deleted = self.source.get().delete_settings().await;
                if deleted.is_ok() {
                    self.change_sharing(Sharing::stop);
                }
                self.round_ended(deleted);
                self.syncing.set(false);
            });
        });
    }

    /// Merges now, once the engine is ready, or once more after the round
    /// under way.
    pub(crate) fn sync_now(self) {
        if !self.sharing.with_untracked(|sharing| sharing.on) {
            return;
        }
        if self.syncing.get_untracked() || !untracked(|| self.engine_ready()) {
            self.sync_again.replace(true);
            return;
        }
        self.syncing.set(true);
        self.owner.run(|| {
            spawn(async move {
                loop {
                    self.sync_again.replace(false);
                    let result = self.round().await;
                    let ended_well = result.is_ok();
                    self.round_ended(result);
                    if ended_well {
                        self.look_at_mailboxes().await;
                    }
                    if !self.sync_again.get() {
                        break;
                    }
                }
                self.syncing.set(false);
            });
        });
    }

    /// Whether the engine answers (tracked).
    fn engine_ready(self) -> bool {
        self.store.is_some_and(|store| store.load() == Load::Ready)
    }

    pub(super) fn keep_sharing(self) {
        self.share_mailboxes();
        if let Some(store) = self.store {
            store.subscribe_events(move |event| {
                if matches!(event, Event::AuthorizationCompleted { .. })
                    && self.sharing.with_untracked(|sharing| sharing.on)
                {
                    self.owner.run(|| {
                        spawn(self.look_at_mailboxes());
                    });
                }
            });
        }
        effect(move || {
            if self.engine_ready() && self.sync_again.replace(false) {
                untracked(|| self.sync_now());
            }
        });
        spawn(async move {
            timer(FIRST_ROUND).await;
            loop {
                self.sync_now();
                timer(ROUND_EVERY).await;
            }
        });
    }

    /// What was shared belongs to one FluxMail account.
    pub(super) fn sharing_of(self, account: &str) {
        if self
            .sharing
            .with_untracked(|sharing| sharing.account != account)
        {
            self.change_sharing(|sharing| {
                *sharing = Sharing {
                    account: account.to_owned(),
                    ..Sharing::default()
                };
            });
        }
    }

    fn change_sharing(self, change: impl FnOnce(&mut Sharing)) {
        self.sharing.update(change);
        self.share_mailboxes();
        let saved = self
            .sharing
            .with_untracked(serde_json::to_string)
            .map_err(|error| error.to_string())
            .and_then(|json| {
                Storage::set_item(SHARING_KEY, json).map_err(|error| format!("{error:?}"))
            });
        if let Err(error) = saved {
            log::warn!("shared settings: the state is not saved: {error}");
        }
    }

    fn round_ended(self, result: Result<(), CloudFailure>) {
        if result == Err(CloudFailure::SignedOut) {
            self.standing.set(Standing::SignedOut);
        }
        self.sharing_failure.set(result.err());
    }

    async fn round(self) -> Result<(), CloudFailure> {
        let store = self.store.ok_or(CloudFailure::Local)?;
        for _ in 0..TRIES {
            let now = self.sharing.get_untracked();
            if !now.on {
                return Ok(());
            }
            let source = self.source.get();
            // Nothing to do here: then the revision is all there is to ask.
            let settled = now.state.is_some()
                && !now.unfinished
                && now.add.is_empty()
                && now.remove.is_empty()
                && !edited(store, &now).await?;
            let known = now.revision.clone().filter(|_| settled);
            let copy = source.settings(known).await?;
            if copy.revision.is_none() && now.revision.is_some() {
                self.change_sharing(Sharing::stop);
                return Err(CloudFailure::Deleted);
            }
            if copy.data.is_none() && copy.revision.is_some() {
                self.change_sharing(|sharing| sharing.synced = ui::now_seconds());
                return Ok(());
            }

            let merge = merge(store, &now, copy.data).await?;
            if !self.sharing.with_untracked(|sharing| sharing.on) {
                return Ok(());
            }
            let revision = if merge.changed {
                let written = source
                    .set_settings(copy.revision, merge.data.clone())
                    .await?;
                match written {
                    Some(revision) => Some(revision),
                    // Another device was faster: merge with what it wrote.
                    None => continue,
                }
            } else {
                copy.revision
            };
            for address in &now.remove {
                source.forget_mailbox(address).await?;
            }
            let mut left_out = now.left_out.clone();
            left_out.extend(merge.withdrawn.iter().cloned());
            let applied = apply(store, &now, left_out, merge.data).await?;
            self.change_sharing(|sharing| {
                // Turned off, or handed to another account, meanwhile.
                if !sharing.on || sharing.account != now.account {
                    return;
                }
                sharing.revision = revision;
                sharing.state = Some(applied.state);
                sharing.unfinished = applied.unfinished;
                sharing.offered = merge.offered;
                sharing.offered.retain(|address| !now.add.contains(address));
                sharing.add.retain(|address| !now.add.contains(address));
                sharing
                    .remove
                    .retain(|address| !now.remove.contains(address));
                for address in merge.withdrawn {
                    if !sharing.left_out.contains(&address) {
                        sharing.left_out.push(address);
                    }
                }
                sharing.synced = ui::now_seconds();
            });
            return Ok(());
        }
        Err(CloudFailure::Unreachable)
    }
}

async fn edited(store: Store, now: &Sharing) -> Result<bool, CloudFailure> {
    let query = Query::SettingsEdited {
        state: now.state.clone(),
        left_out: now.left_out.clone(),
    };
    match store.query_raw(query).await {
        Ok(Response::SettingsEdited(edited)) => Ok(edited),
        Ok(_) => Err(CloudFailure::Local),
        Err(failure) => Err(refused(&failure)),
    }
}

async fn merge(
    store: Store,
    now: &Sharing,
    cloud: Option<Bytes>,
) -> Result<SettingsMerge, CloudFailure> {
    let query = Query::MergeSettings {
        cloud,
        state: now.state.clone(),
        left_out: now.left_out.clone(),
        remove: now.remove.clone(),
    };
    match store.query_raw(query).await {
        Ok(Response::MergeSettings(merge)) => Ok(merge),
        Ok(_) => Err(CloudFailure::Local),
        Err(failure) => Err(refused(&failure)),
    }
}

async fn apply(
    store: Store,
    now: &Sharing,
    left_out: Vec<EmailAddress>,
    data: Bytes,
) -> Result<SettingsApplied, CloudFailure> {
    let (sender, applied) = async_channel::bounded(1);
    let listener = store.subscribe_events(move |event| {
        if let Event::SettingsApplied(applied) = event
            && sender.try_send(applied.clone()).is_err()
        {
            log::debug!("shared settings: a second answer is not waited for");
        }
    });
    let sent = store
        .send_raw(Command::ApplySettings {
            data,
            state: now.state.clone(),
            left_out,
            add: now.add.clone(),
        })
        .await;
    let result = match sent {
        Ok(()) => match race(applied.recv(), timer(APPLYING)).await {
            Either::First(Ok(applied)) => Ok(applied),
            Either::First(Err(_)) | Either::Second(()) => Err(CloudFailure::Local),
        },
        Err(failure) => Err(refused(&failure)),
    };
    store.unsubscribe_event(listener);
    result
}

fn refused(failure: &Failure) -> CloudFailure {
    log::warn!("shared settings: the engine refused: {:?}", failure.kind);
    if failure.kind == FailureKind::Unsupported {
        CloudFailure::TooNew
    } else {
        CloudFailure::Local
    }
}
