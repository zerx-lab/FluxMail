//! Commands on accounts: add, configure, remove and sync.

use fluxmail_proto::{AccountId, Event, NewAccount, ServerSettings};

use super::Engine;
use crate::{Error, SecretSlot, StorageError, driver};

impl Engine {
    pub(super) fn add_account(&self, account: NewAccount) -> Result<(), Error> {
        let account = NewAccount {
            display_name: display_name(&account.display_name)?,
            address: account.address,
        };
        // The storage lock is held until the events are out, so subscribers
        // receive events in the order the changes were applied.
        let mut storage = self.shared.lock()?;
        match storage.insert_account(&account) {
            Ok(stored) => {
                storage.publish(Event::AccountAdded(stored));
                Ok(())
            }
            Err(StorageError::Duplicate) => Err(Error::AccountExists(account.address)),
            Err(error) => Err(Error::Storage(error)),
        }
    }

    pub(super) fn configure_account(
        &self,
        id: AccountId,
        settings: &ServerSettings,
        secret: Option<&str>,
    ) -> Result<(), Error> {
        let kept = driver::validate(settings, secret)?;
        // One configuration at a time: the password and the settings of
        // concurrent calls must not interleave.
        let _serial = self.shared.serialize_configure();
        if self.shared.lock()?.account(id)?.is_none() {
            return Err(Error::AccountNotFound(id));
        }
        // Prove the settings work before keeping anything: a refused login
        // leaves the account and its password as they were. The storage is
        // free while the server answers.
        driver::verify(&self.shared, id, settings, secret)?;
        let Some(password) = kept else {
            return self.keep_settings(id, settings);
        };
        let slot = SecretSlot::Password(id);
        let previous = self.shared.secrets.get(slot)?;
        self.shared.secrets.set(slot, password)?;
        match self.store_settings(id, settings) {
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
    fn keep_settings(&self, id: AccountId, settings: &ServerSettings) -> Result<(), Error> {
        if self.store_settings(id, settings)? {
            Ok(())
        } else {
            Err(Error::AccountNotFound(id))
        }
    }

    /// Keeps the account's new settings, announces them and has its worker
    /// log in again. `false` when the account no longer exists.
    fn store_settings(&self, id: AccountId, settings: &ServerSettings) -> Result<bool, Error> {
        let mut storage = self.shared.lock()?;
        let Some(account) = storage.set_account_settings(id, settings)? else {
            return Ok(false);
        };
        storage.publish(Event::AccountUpdated(account));
        self.shared.reconnect(id);
        Ok(true)
    }

    pub(super) fn remove_account(&self, id: AccountId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let account = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
        if !storage.delete_account(id)? {
            return Err(Error::AccountNotFound(id));
        }
        self.shared.stop_worker(id);
        storage.publish(Event::AccountRemoved { id });
        drop(storage);
        // Secrets exist only once settings were accepted.
        if account.settings.is_some() {
            for slot in [SecretSlot::Password(id), SecretSlot::OAuthRefresh(id)] {
                if let Err(error) = self.shared.secrets.delete(slot) {
                    log::warn!("cannot forget a secret of removed account {id}: {error}");
                }
            }
        }
        Ok(())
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
