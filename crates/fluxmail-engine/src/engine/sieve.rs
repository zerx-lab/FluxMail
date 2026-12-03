//! Server-side filters: ManageSieve scripts.

use fluxmail_proto::{AccountId, Event, ServerSettings, SieveScript};

use super::Engine;
use super::rules::sieve_events;
use crate::driver::credentials;
use crate::{Error, Login, RemoteError, RemoteErrorKind, SieveSession};

impl Engine {
    pub(super) fn sieve_scripts(&self, account: AccountId) -> Result<Vec<SieveScript>, Error> {
        self.with_sieve(account, list)
    }

    pub(super) fn put_sieve_script(
        &self,
        account: AccountId,
        script: SieveScript,
    ) -> Result<(), Error> {
        self.change_sieve(account, |session| {
            store(session, &script.name, &script.content)?;
            let activation = if script.active {
                session.activate(Some(&script.name))
            } else {
                Ok(())
            };
            Ok(activation)
        })
    }

    pub(super) fn delete_sieve_script(
        &self,
        account: AccountId,
        name: String,
    ) -> Result<(), Error> {
        self.change_sieve(account, |session| session.delete(&name).map(Ok))
    }

    pub(super) fn rename_sieve_script(
        &self,
        account: AccountId,
        from: String,
        to: String,
    ) -> Result<(), Error> {
        self.change_sieve(account, |session| session.rename(&from, &to).map(Ok))
    }

    pub(super) fn activate_sieve_script(
        &self,
        account: AccountId,
        name: Option<String>,
    ) -> Result<(), Error> {
        self.change_sieve(account, |session| session.activate(name.as_deref()).map(Ok))
    }

    fn change_sieve(
        &self,
        account: AccountId,
        change: impl FnOnce(&mut dyn SieveSession) -> Result<Result<(), RemoteError>, RemoteError>,
    ) -> Result<(), Error> {
        let _serial = self.shared.serialize_configure();
        let (scripts, result) = self.with_sieve(account, |session| {
            let result = change(session)?;
            match list(session) {
                Ok(scripts) => Ok((scripts, result)),
                Err(error) => Err(result.err().unwrap_or(error)),
            }
        })?;
        self.announce_scripts(account, scripts)?;
        Ok(result?)
    }

    /// Announces the account's scripts as they are now, and the rules and
    /// automatic reply they hold (see [`sieve_events`]).
    pub(super) fn announce_scripts(
        &self,
        account: AccountId,
        scripts: Vec<SieveScript>,
    ) -> Result<(), Error> {
        let storage = self.shared.lock()?;
        if storage.account(account)?.is_none() {
            return Err(Error::AccountNotFound(account));
        }
        let derived = sieve_events(&*storage, account, &scripts);
        storage.publish(Event::SieveScriptsChanged { account, scripts });
        match derived {
            Ok(events) => {
                for event in events {
                    storage.publish(event);
                }
            }
            // The scripts did change; what they say about rules reads again,
            // and fails the same way, when asked for.
            Err(error) => log::warn!("rules of account {account} are not readable: {error}"),
        }
        Ok(())
    }

    /// Runs `operation` on a session signed in to the account's ManageSieve
    /// server, off the storage lock.
    pub(super) fn with_sieve<T>(
        &self,
        account: AccountId,
        operation: impl FnOnce(&mut dyn SieveSession) -> Result<T, RemoteError>,
    ) -> Result<T, Error> {
        let settings = self
            .shared
            .lock()?
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
            .settings
            .ok_or(Error::AccountNotConfigured(account))?;
        let ServerSettings::Imap(settings) = settings else {
            return Err(no_sieve());
        };
        let server = settings.sieve.as_ref().ok_or_else(no_sieve)?;
        let secret = credentials::resolve(&self.shared, account, settings.auth, None)?;
        let mut session = self.shared.sieve.connect(
            server,
            &Login {
                username: &settings.username,
                credential: secret.credential(),
            },
        )?;
        let result = operation(&mut *session);
        session.logout();
        Ok(result?)
    }
}

/// Every script of the account, with its text.
pub(super) fn list(session: &mut dyn SieveSession) -> Result<Vec<SieveScript>, RemoteError> {
    session
        .list()?
        .into_iter()
        .map(|(name, active)| {
            let content = session.get(&name)?;
            Ok(SieveScript {
                name,
                active,
                content,
            })
        })
        .collect()
}

/// Has the server check `content`, then stores it as script `name`. A server
/// that predates `CHECKSCRIPT` checks it as it stores it. A script the
/// server refuses is [`RemoteErrorKind::InvalidInput`], with the server's
/// message, and nothing is stored.
pub(super) fn store(
    session: &mut dyn SieveSession,
    name: &str,
    content: &str,
) -> Result<(), RemoteError> {
    match session.check(content) {
        Err(error) if error.kind == RemoteErrorKind::Unsupported => {}
        checked => checked?,
    }
    session.put(name, content)
}

fn no_sieve() -> Error {
    RemoteError::new(
        RemoteErrorKind::Unsupported,
        "the account has no ManageSieve endpoint",
    )
    .into()
}

#[cfg(test)]
pub(super) mod fake;
#[cfg(test)]
mod tests;
