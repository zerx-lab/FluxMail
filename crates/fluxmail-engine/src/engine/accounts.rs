//! Commands on accounts: add, configure, remove and sync.

mod outgoing_change;
mod removal;

use std::borrow::Cow;
use std::sync::PoisonError;

use fluxmail_proto::{
    AccountId, Auth, EmailAddress, Event, NewAccount, OAuthProvider, OutboxId, SearchScope,
    ServerSettings,
};

use super::{Engine, authorize, keys, outgoing, reminders};
use crate::parked::LeftMailbox;
use crate::pop::maildrop_rename;
use crate::shared::{Ctx, Locked};
use crate::{
    AuthError, AuthErrorKind, DiscoveryError, Error, SecretSlot, StorageError, driver, ops,
};
pub(super) use outgoing_change::destination_changed;

impl Engine {
    pub(super) fn add_account(&self, account: NewAccount) -> Result<(), Error> {
        let account = NewAccount {
            display_name: display_name(&account.display_name)?,
            address: account.address,
        };
        // The storage lock is held until the events are out, so subscribers
        // receive events in the order the changes were applied.
        let mut storage = self.shared.lock()?;
        match storage.insert_account_with_identity(&account) {
            Ok((stored, identity)) => {
                let account = stored.id;
                storage.publish(Event::AccountAdded(stored));
                storage.publish(Event::IdentitiesChanged {
                    account,
                    identities: vec![identity],
                });
                Ok(())
            }
            Err(StorageError::Duplicate) => Err(Error::AccountExists(account.address)),
            Err(error) => Err(Error::Storage(error)),
        }
    }

    /// What discovery knows of `address`, best first. A connection without
    /// encryption is something a person sets up by hand; no lookup proposes
    /// one, so an answer with such a candidate is refused rather than
    /// passed on.
    pub(super) fn discovered_settings(
        &self,
        address: &EmailAddress,
    ) -> Result<Vec<ServerSettings>, Error> {
        let found = self.shared.discovery.discover(address)?;
        if found.iter().any(ServerSettings::is_unencrypted) {
            return Err(DiscoveryError::new("discovery proposed an unencrypted connection").into());
        }
        Ok(found)
    }

    /// Renames the account as shown to people: the display name is
    /// validated like the one of [`add_account`](Self::add_account). The
    /// address and the identities stay as they are; a change that leaves
    /// the stored name as it is sends nothing.
    pub(super) fn update_account(&self, id: AccountId, display_name: &str) -> Result<(), Error> {
        let display_name = self::display_name(display_name)?;
        let mut storage = self.shared.lock()?;
        let current = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
        if current.display_name == display_name {
            return Ok(());
        }
        let updated = storage
            .set_account_display_name(id, &display_name)?
            .ok_or(Error::AccountNotFound(id))?;
        storage.publish(Event::AccountUpdated(updated));
        Ok(())
    }

    /// Sets a custom sync interval (in seconds) for `id`, or restores the
    /// engine default when `None`.
    pub(super) fn set_account_sync_interval(
        &self,
        id: AccountId,
        interval_secs: Option<u32>,
    ) -> Result<(), Error> {
        if let Some(secs) = interval_secs
            && !(fluxmail_proto::Account::MIN_SYNC_INTERVAL_SECS
                ..=fluxmail_proto::Account::MAX_SYNC_INTERVAL_SECS)
                .contains(&secs)
        {
            return Err(Error::InvalidSyncInterval);
        }
        let changed = {
            let mut storage = self.shared.lock()?;
            let current = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
            if current.sync_interval_secs == interval_secs {
                false
            } else {
                let updated = storage
                    .set_account_sync_interval(id, interval_secs)?
                    .ok_or(Error::AccountNotFound(id))?;
                storage.publish(Event::AccountUpdated(updated));
                true
            }
        };
        if changed {
            self.shared.reschedule_account(id);
        }
        Ok(())
    }

    /// Signs in with `settings` and keeps them. `abandon` is what
    /// [`switch_mailbox`](Self::switch_mailbox) may drop.
    pub(super) fn configure_account(
        &self,
        id: AccountId,
        settings: &ServerSettings,
        secret: Option<&str>,
        abandon: &[OutboxId],
        review: outgoing_change::Review<'_>,
    ) -> Result<(), Error> {
        if settings.auth() == Auth::Token && !matches!(settings, ServerSettings::Jmap(_)) {
            return Err(AuthError::new(
                AuthErrorKind::Invalid,
                "API tokens require a JMAP account",
            )
            .into());
        }
        let kept = driver::validate(settings, secret)?;
        // One configuration at a time: the password and the settings of
        // concurrent calls must not interleave.
        let _serial = self.shared.serialize_configure();
        {
            let storage = self.shared.lock()?;
            let account = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
            outgoing_change::check(&*storage, &account, settings, review)?;
        }
        // Prove the settings work before keeping anything: a refused login
        // leaves the account and its password as they were. The storage is
        // free while the server answers.
        driver::verify(&self.shared, id, settings, secret)?;
        let Some(password) = kept else {
            return self.keep_settings(id, settings, abandon, review);
        };
        {
            // Verification may take long enough for more mail to arrive.
            // Do not replace the password on an already stale review.
            let storage = self.shared.lock()?;
            let account = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
            outgoing_change::check(&*storage, &account, settings, review)?;
        }
        let slot = SecretSlot::Password(id);
        let previous = self.shared.secrets.get(slot)?;
        self.shared.secrets.set(slot, password)?;
        match self.store_reviewed_settings(id, settings, abandon, review) {
            Ok(true) => Ok(()),
            Ok(false) => {
                // The account was removed while the server was answering.
                if let Err(error) = self.shared.secrets.delete(slot) {
                    log::warn!("cannot forget the password of removed account {id}: {error}");
                }
                Err(Error::AccountNotFound(id))
            }
            Err(error) => {
                // The settings were not kept: so must not be the password.
                let restored = match previous {
                    Some(previous) => self.shared.secrets.set(slot, &previous),
                    None => self.shared.secrets.delete(slot),
                };
                if let Err(restore) = restored {
                    log::warn!("cannot restore the password of account {id}: {restore}");
                }
                Err(error)
            }
        }
    }

    /// Keeps settings whose credentials live elsewhere (an OAuth 2.0 grant's
    /// do): there is no password to keep.
    fn keep_settings(
        &self,
        id: AccountId,
        settings: &ServerSettings,
        abandon: &[OutboxId],
        review: outgoing_change::Review<'_>,
    ) -> Result<(), Error> {
        if self.store_reviewed_settings(id, settings, abandon, review)? {
            Ok(())
        } else {
            Err(Error::AccountNotFound(id))
        }
    }

    /// Keeps the account's new settings, announces them and has its worker
    /// log in again. `false` when the account no longer exists.
    pub(super) fn store_settings(
        &self,
        id: AccountId,
        settings: &ServerSettings,
        abandon: &[OutboxId],
    ) -> Result<bool, Error> {
        self.store_reviewed_settings(id, settings, abandon, None)
    }

    fn store_reviewed_settings(
        &self,
        id: AccountId,
        settings: &ServerSettings,
        abandon: &[OutboxId],
        review: outgoing_change::Review<'_>,
    ) -> Result<bool, Error> {
        // A custom OAuth client's secret belongs to its grant in the secret
        // store, never to the settings the app and the database hold.
        let settings = without_oauth_secret(settings);
        let settings = settings.as_ref();
        let mut storage = self.shared.lock()?;
        let Some(account) = storage.account(id)? else {
            return Ok(false);
        };
        // One lock covers this final check and publishing the new settings.
        outgoing_change::check(&*storage, &account, settings, review)?;
        let previous = account.settings;
        if let Some(previous) = &previous
            && opens_other_mailbox(&*storage, id, previous, settings)?
        {
            return self.switch_mailbox(storage, id, previous, settings, abandon);
        }
        let rename = match &previous {
            Some(previous) => maildrop_rename(&*storage, id, previous, settings)?,
            None => None,
        };
        let stored = match &rename {
            Some(rename) => storage.move_maildrop(id, settings, rename)?,
            None => storage.set_account_settings(id, settings)?,
        };
        let Some((account, identity)) = stored else {
            return Ok(false);
        };
        if let Some(identity) = identity {
            storage.publish(Event::IdentitiesChanged {
                account: id,
                identities: vec![identity],
            });
        }
        storage.publish(Event::AccountUpdated(account));
        if LeftMailbox::of(previous.as_ref(), settings) == Some(LeftMailbox::Chosen) {
            // Storage parked that mailbox's calendars with their alarms.
            storage.publish(Event::CalendarsChanged);
            storage.wake_snooze();
        }
        outgoing::resume_accepted(&mut storage, id)?;
        self.shared.submissions.forget(id);
        self.shared.sieve_sessions.forget(id);
        self.shared.reconnect(id);
        Ok(true)
    }

    /// [`store_settings`](Self::store_settings) for settings that open
    /// another mailbox of the same login. What waits to reach the old one
    /// would reach the new one instead, so it has to be done first; the
    /// changes made for a mailbox that is gone can reach nothing and go
    /// with it, as do the messages its server holds that `abandon` names.
    /// The copy kept here of the old mailbox goes too: the new one may use
    /// the same ids for other folders and messages.
    fn switch_mailbox(
        &self,
        mut storage: Locked<'_>,
        id: AccountId,
        previous: &ServerSettings,
        settings: &ServerSettings,
        abandon: &[OutboxId],
    ) -> Result<bool, Error> {
        let unavailable = self.shared.mailbox_unavailable(id);
        let outbox = storage.outbox(Some(id))?;
        let mut waiting = outbox.len();
        let mut abandoned = Vec::new();
        if unavailable {
            abandoned.extend(
                outbox
                    .iter()
                    .filter(|entry| outgoing::is_server_pending(entry))
                    .map(|entry| entry.item.id)
                    .filter(|entry| abandon.contains(entry)),
            );
            waiting -= abandoned.len();
        } else {
            waiting += ops::waiting(&*storage, id)?;
            waiting += storage.dirty_messages(id)?.len();
        }
        if waiting > 0 {
            return Err(Error::MailboxInUse { waiting });
        }
        // The worker names the mailbox when it connects, which it may never
        // have done with one that is gone.
        if let ServerSettings::Jmap(previous) = previous
            && let Some(opened) = &previous.account_id
            && storage.opened_mailbox(id)?.is_none()
        {
            let name = driver::jmap::mailbox_name(previous, opened);
            storage.set_opened_mailbox(id, &name)?;
        }
        let Some(switched) = storage.switch_mailbox(id, settings, &abandoned)? else {
            return Ok(false);
        };
        // The worker may be in the middle of a round over the old mailbox:
        // stopped, it stores nothing more of it.
        self.shared.stop_worker(id);
        // The new calendar can be restored offline for an explicitly
        // named mailbox. A default mailbox must wait for the server's id.
        if let ServerSettings::Jmap(next) = settings
            && let Some(opened) = &next.account_id
            && storage
                .set_opened_mailbox(id, &driver::jmap::mailbox_name(next, opened))
                .is_err()
        {
            // The settings and switch have committed. Keep the old calendar
            // isolated and retry during connection without rolling back auth.
            log::warn!("cannot restore account {id}'s calendar before connecting");
        }
        if let Some(identity) = switched.identity {
            storage.publish(Event::IdentitiesChanged {
                account: id,
                identities: vec![identity],
            });
        }
        storage.publish(Event::AccountUpdated(switched.account));
        storage.publish(Event::CalendarsChanged);
        storage.wake_snooze();
        if !switched.removed.is_empty() {
            storage.publish(Event::MessagesRemoved {
                ids: switched.removed,
            });
        }
        let mailboxes = storage
            .mailboxes(Some(id))?
            .into_iter()
            .map(|stored| stored.mailbox)
            .collect();
        storage.publish(Event::MailboxesChanged {
            account: id,
            mailboxes,
        });
        ops::announce(&storage, id);
        if !abandoned.is_empty() {
            outgoing::announce_outbox(&storage)?;
        }
        reminders::announce(&storage)?;
        self.shared.start_worker(id);
        Ok(true)
    }

    pub(super) fn account_removal_impact(
        &self,
        id: AccountId,
    ) -> Result<fluxmail_proto::AccountRemovalImpact, Error> {
        let storage = self.shared.lock()?;
        removal::Assets::read(&*storage, id)?.impact(&*storage)
    }

    /// Only a POP3 account is held: its downloads are the only copies a
    /// removal would count, and they keep coming while it is asked about.
    /// Quitting before the answer leaves the arrivals its rules were waiting
    /// with unfiltered, which is not worth that risk for any other account.
    pub(super) fn hold_downloads(&self, id: AccountId, hold: bool) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        if hold
            && !matches!(
                storage.account(id)?.and_then(|row| row.settings),
                Some(ServerSettings::Pop3(_))
            )
        {
            return Ok(());
        }
        let changed = storage.hold_downloads(id, hold);
        drop(storage);
        if hold {
            // What the rules are changing on one message is part of what
            // gets counted next.
            let pass = self.shared.rules_pass(id);
            drop(pass.lock().unwrap_or_else(PoisonError::into_inner));
        } else if changed {
            // Takes up what a round left when it met the hold.
            self.shared.request_sync(id);
        }
        Ok(())
    }

    pub(super) fn remove_account(
        &self,
        id: AccountId,
        expected: Option<&fluxmail_proto::AccountRemovalImpact>,
    ) -> Result<(), Error> {
        let shared = &self.shared;
        let key_changes = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
        authorize::remove_with_grant(shared, id, move |unsaved| {
            let mut storage = shared.lock()?;
            let assets = removal::Assets::read(&*storage, id)?;
            // No worker can write between this check and delete_account.
            // On a conflict no events, revocations or key changes have run.
            if let Some(expected) = expected
                && assets.impact(&*storage)? != *expected
            {
                return Err(Error::AccountRemovalChanged);
            }
            let had_outbox = !assets.outbox.is_empty();
            let removal::Assets {
                account,
                private,
                signing,
                ..
            } = assets;
            let had_proxy = storage
                .network()?
                .account_proxies
                .iter()
                .any(|entry| entry.account == id);
            let had_card_dav = storage.card_dav(id)?.is_some();
            // A saved search that cannot be read must not keep the account:
            // there is no list to announce then either.
            let had_searches = match storage.saved_searches() {
                Ok(saved) => saved
                    .iter()
                    .any(|saved| saved.search.scope == SearchScope::Account(id)),
                Err(error) => {
                    log::warn!("cannot read the saved searches of removed account {id}: {error}");
                    false
                }
            };
            let had_calendars = storage.calendars().map_or_else(
                |error| {
                    log::warn!("cannot read the calendars of removed account {id}: {error}");
                    true
                },
                |held| held.iter().any(|calendar| calendar.account == Some(id)),
            );
            if !storage.delete_account(id)? {
                return Err(Error::AccountNotFound(id));
            }
            self.subscriptions.forget_account(id);
            self.clear_calendar_reminder_cache();
            self.shared.stop_worker(id);
            storage.publish(Event::AccountRemoved { id });
            let events = (|| {
                if !private.is_empty() {
                    keys::announce_keys(&storage)?;
                }
                if had_outbox {
                    outgoing::announce_outbox(&storage)?;
                }
                if had_calendars {
                    storage.publish(Event::CalendarsChanged);
                    storage.publish(Event::CalendarEventsChanged);
                }
                if had_searches {
                    storage.publish(Event::SavedSearchesChanged(storage.saved_searches()?));
                }
                Ok(())
            })();
            drop(storage);

            // An unlocked key's plain secret lives in memory: it goes with the key.
            shared
                .unlocked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|key, _| !private.contains(key));
            for slot in private.into_iter().map(SecretSlot::PrivateKey).chain(
                signing
                    .into_iter()
                    .map(|setup| SecretSlot::DkimKey(setup.identity)),
            ) {
                keys::forget_secret(shared, slot);
            }
            // Its own proxy's password goes with it; the proxy row went with the account.
            if had_proxy {
                keys::forget_secret(shared, SecretSlot::AccountProxyPassword(id));
            }
            if had_card_dav {
                keys::forget_secret(shared, SecretSlot::CardDavPassword(id));
            }
            // The key changes are done; the provider may now take its time.
            drop(key_changes);
            // A grant the app holds is given back before it is forgotten,
            // however the account signs in now: one that went over to a
            // password still has the grant from before.
            authorize::revoke_grant(shared, id, unsaved);
            if account.settings.is_some() {
                keys::forget_secret(shared, SecretSlot::Password(id));
                keys::forget_secret(shared, SecretSlot::OAuthRefresh(id));
                keys::forget_secret(shared, SecretSlot::OAuthClient(id));
            } else {
                // An account still being signed in may hold a grant and the
                // client registered for it; one that holds none leaves the
                // store alone.
                for slot in [SecretSlot::OAuthRefresh(id), SecretSlot::OAuthClient(id)] {
                    match shared.secrets.get(slot) {
                        Ok(Some(_)) => keys::forget_secret(shared, slot),
                        Ok(None) => {}
                        Err(error) => {
                            log::warn!("cannot look up {slot:?} of removed account {id}: {error}")
                        }
                    }
                }
            }
            Ok(events)
        })?
    }

    pub(super) fn sync(&self, account: Option<AccountId>) -> Result<(), Error> {
        let storage = self.shared.lock()?;
        match account {
            Some(id) => {
                let account = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
                if account.settings.is_none() {
                    return Err(Error::AccountNotConfigured(id));
                }
                self.shared.wake(id);
            }
            None => {
                for account in storage
                    .accounts()?
                    .iter()
                    .filter(|account| account.settings.is_some())
                {
                    self.shared.wake(account.id);
                }
            }
        }
        Ok(())
    }
}

/// Gives the messages a complete round brought back what was parked of them
/// when the account last switched away from the mailbox it has open. Only
/// after a complete round: a reminder that is due by now must see the
/// answers that came with it.
pub(crate) fn restore_parked(ctx: &Ctx<'_>) -> Result<(), Error> {
    let mut storage = ctx.lock()?;
    let restored = storage.restore_parked(ctx.account)?;
    if !restored.is_empty() {
        storage.publish(Event::MessagesUpserted(restored));
        reminders::announce(&storage)?;
        storage.wake_snooze();
    }
    // A plain invitation can have no tags, snooze or saved record at all.
    if storage.restore_calendar_sources(ctx.account)? {
        storage.publish(Event::CalendarEventsChanged);
    }
    Ok(())
}

/// `settings` without the client secret of a custom OAuth provider.
fn without_oauth_secret(settings: &ServerSettings) -> Cow<'_, ServerSettings> {
    fn holds_secret(auth: &Auth) -> bool {
        matches!(auth, Auth::OAuth2(OAuthProvider::Custom(custom)) if custom.holds_secret())
    }
    fn strip(auth: &mut Auth) {
        if let Auth::OAuth2(provider) = auth {
            *provider = provider.without_secret().into_owned();
        }
    }
    match settings {
        ServerSettings::Imap(imap) if holds_secret(&imap.auth) => {
            let mut imap = imap.clone();
            strip(&mut imap.auth);
            Cow::Owned(ServerSettings::Imap(imap))
        }
        ServerSettings::Pop3(pop3) if holds_secret(&pop3.auth) => {
            let mut pop3 = pop3.clone();
            strip(&mut pop3.auth);
            Cow::Owned(ServerSettings::Pop3(pop3))
        }
        ServerSettings::Jmap(jmap) if holds_secret(&jmap.auth) => {
            let mut jmap = jmap.clone();
            strip(&mut jmap.auth);
            Cow::Owned(ServerSettings::Jmap(jmap))
        }
        _ => Cow::Borrowed(settings),
    }
}

/// Folder and message ids are local to a login on one JMAP server. A
/// different login using the very same account id must also start fresh.
fn opens_other_mailbox(
    storage: &dyn crate::Storage,
    id: AccountId,
    previous: &ServerSettings,
    next: &ServerSettings,
) -> Result<bool, StorageError> {
    let (ServerSettings::Jmap(previous), ServerSettings::Jmap(next)) = (previous, next) else {
        return Ok(false);
    };
    if driver::jmap::same_mailbox(previous, next) {
        return Ok(false);
    }
    // Choosing the default instead of a named id (or vice versa) always
    // follows the mailbox switch flow. An unconnected account without a
    // remote cache still uses the normal outgoing-server review on edits.
    Ok(next.account_id != previous.account_id
        || storage.opened_mailbox(id)?.is_some()
        || storage
            .mailboxes(Some(id))?
            .iter()
            .any(|folder| !folder.local))
}

/// The display name as stored: trimmed, bounded, free of control characters
/// (it ends up in message headers).
fn display_name(raw: &str) -> Result<String, Error> {
    let name = raw.trim();
    if name.chars().any(char::is_control) {
        return Err(Error::DisplayNameControlCharacters);
    }
    if name.chars().count() > Engine::MAX_DISPLAY_NAME_CHARS {
        return Err(Error::DisplayNameTooLong);
    }
    Ok(name.to_owned())
}
