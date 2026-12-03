//! Server-side filters: ManageSieve scripts.

use fluxmail_proto::{AccountId, Event, ServerSettings, SieveScript};

use super::Engine;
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
            session.put(&script.name, &script.content)?;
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
        let storage = self.shared.lock()?;
        if storage.account(account)?.is_none() {
            return Err(Error::AccountNotFound(account));
        }
        storage.publish(Event::SieveScriptsChanged { account, scripts });
        Ok(result?)
    }

    fn with_sieve<T>(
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

fn list(session: &mut dyn SieveSession) -> Result<Vec<SieveScript>, RemoteError> {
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

fn no_sieve() -> Error {
    RemoteError::new(
        RemoteErrorKind::Unsupported,
        "the account has no ManageSieve endpoint",
    )
    .into()
}

#[cfg(test)]
mod tests;
