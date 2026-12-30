//! Server-side filters: ManageSieve scripts, and a JMAP account's scripts
//! (RFC 9661) through the same commands.

use fluxmail_proto::{AccountId, Event, ServerSettings, SieveScript};

use super::Engine;
use super::rules::sieve_events;
use crate::driver::{self, credentials};
use crate::{Error, Login, RemoteError, RemoteErrorKind, SieveSession};

/// What a change to the account's scripts did on the server.
pub(super) struct Stored {
    /// How the last step ended: a script is stored even when the step after
    /// it, activating it, failed.
    pub(super) outcome: Result<(), RemoteError>,
    /// What the server warned about as it took the script.
    pub(super) warnings: Vec<String>,
}

impl Stored {
    /// A step that cannot warn: it ended as `()` says.
    fn done(_: ()) -> Self {
        Self {
            outcome: Ok(()),
            warnings: Vec::new(),
        }
    }
}

impl Engine {
    pub(super) fn sieve_scripts(&self, account: AccountId) -> Result<Vec<SieveScript>, Error> {
        self.with_sieve(account, list)
    }

    pub(super) fn put_sieve_script(
        &self,
        account: AccountId,
        script: SieveScript,
    ) -> Result<(), Error> {
        self.change_sieve(account, &script.name, |session| {
            let warnings = store(session, &script.name, &script.content)?;
            let outcome = if script.active {
                session.activate(Some(&script.name))
            } else {
                Ok(())
            };
            Ok(Stored { outcome, warnings })
        })
    }

    pub(super) fn delete_sieve_script(
        &self,
        account: AccountId,
        name: String,
    ) -> Result<(), Error> {
        self.change_sieve(account, &name, |session| {
            session.delete(&name).map(Stored::done)
        })
    }

    pub(super) fn rename_sieve_script(
        &self,
        account: AccountId,
        from: String,
        to: String,
    ) -> Result<(), Error> {
        self.change_sieve(account, &to, |session| {
            session.rename(&from, &to).map(Stored::done)
        })
    }

    pub(super) fn activate_sieve_script(
        &self,
        account: AccountId,
        name: Option<String>,
    ) -> Result<(), Error> {
        self.change_sieve(account, name.as_deref().unwrap_or_default(), |session| {
            session.activate(name.as_deref()).map(Stored::done)
        })
    }

    fn change_sieve(
        &self,
        account: AccountId,
        script: &str,
        change: impl FnOnce(&mut dyn SieveSession) -> Result<Stored, RemoteError>,
    ) -> Result<(), Error> {
        let _serial = self.shared.serialize_configure();
        let (scripts, stored) = self.with_sieve(account, |session| {
            let stored = change(session)?;
            match list(session) {
                Ok(scripts) => Ok((scripts, stored)),
                Err(error) => Err(stored.outcome.err().unwrap_or(error)),
            }
        })?;
        self.announce_scripts(account, scripts)?;
        self.announce_warnings(account, script, stored.warnings)?;
        Ok(stored.outcome?)
    }

    /// Tells the subscribers what the server warned about in `script`; says
    /// nothing when it warned about nothing. Call it after
    /// [`announce_scripts`](Self::announce_scripts), whose events it
    /// follows.
    pub(super) fn announce_warnings(
        &self,
        account: AccountId,
        script: &str,
        warnings: Vec<String>,
    ) -> Result<(), Error> {
        if !warnings.is_empty() {
            self.shared.lock()?.publish(Event::SieveWarnings {
                account,
                script: script.to_owned(),
                warnings,
            });
        }
        Ok(())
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
    /// server, off the storage lock. The session the account's last
    /// operation left (see [`Pool`]) is reused when it still answers.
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
        let _scope = self.shared.network.enter(account);
        // A JMAP server keeps its scripts behind the account's own
        // connection (RFC 9661); it has no ManageSieve endpoint to keep a
        // session to.
        if let ServerSettings::Jmap(jmap) = &settings {
            let mut session = driver::jmap::open_for_rules(&self.shared, account, jmap)?.sieve()?;
            let result = operation(&mut *session);
            session.logout();
            return Ok(result?);
        }
        let server = settings.sieve().ok_or_else(no_sieve)?;
        let username = settings.username().ok_or_else(no_sieve)?;
        let pool = &self.shared.sieve_sessions;
        let mut session = match pool.probed(account, server, username, self.shared.clock.now()) {
            Some(session) => session,
            None => {
                let secret = credentials::resolve(&self.shared, account, &settings.auth(), None)?;
                self.shared.sieve.connect(
                    server,
                    &Login {
                        username,
                        credential: secret.credential(),
                    },
                )?
            }
        };
        let result = operation(&mut *session);
        // A session that failed may be out of step with the server; one of a
        // server without `NOOP` cannot be probed.
        if result.is_ok() && session.capabilities().version.is_some() {
            pool.keep(
                account,
                server.clone(),
                username.to_owned(),
                session,
                self.shared.clock.now(),
            );
        } else {
            session.logout();
        }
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

/// Has the server check `content`, asks it for room, then stores it as
/// script `name`. A server that predates `CHECKSCRIPT` checks it as it
/// stores it; one that does not know `HAVESPACE` says so when it stores.
/// A script the server refuses is [`RemoteErrorKind::InvalidInput`], with
/// the server's message, and nothing is stored; one it takes but warns
/// about returns the warnings (those of the check and of the store, each
/// once).
pub(super) fn store(
    session: &mut dyn SieveSession,
    name: &str,
    content: &str,
) -> Result<Vec<String>, RemoteError> {
    let mut warnings = match session.check(content) {
        Err(error) if error.kind == RemoteErrorKind::Unsupported => Vec::new(),
        checked => checked?,
    };
    match session.have_space(name, content.len()) {
        Err(error) if error.kind == RemoteErrorKind::Unsupported => {}
        space => space?,
    }
    for warning in session.put(name, content)? {
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }
    Ok(warnings)
}

fn no_sieve() -> Error {
    RemoteError::new(
        RemoteErrorKind::Unsupported,
        "the account has no ManageSieve endpoint",
    )
    .into()
}

mod pool;
pub(crate) use pool::Pool;

#[cfg(test)]
pub(super) mod fake;
#[cfg(test)]
mod tests;
