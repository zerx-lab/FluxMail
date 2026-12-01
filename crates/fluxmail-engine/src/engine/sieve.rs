//! Server-side filters: ManageSieve scripts.
//!
//! Not implemented yet. Each method below answers one proto command or
//! query and is filled in with the [`SieveConnector`](crate::SieveConnector).

use fluxmail_proto::{AccountId, SieveScript};

use super::Engine;
use crate::Error;

impl Engine {
    /// [`Query::SieveScripts`](fluxmail_proto::Query::SieveScripts).
    pub(super) fn sieve_scripts(&self, _account: AccountId) -> Result<Vec<SieveScript>, Error> {
        Err(Error::Pending("SieveScripts"))
    }

    /// [`Command::PutSieveScript`](fluxmail_proto::Command::PutSieveScript).
    pub(super) fn put_sieve_script(
        &self,
        _account: AccountId,
        _script: SieveScript,
    ) -> Result<(), Error> {
        Err(Error::Pending("PutSieveScript"))
    }

    /// [`Command::DeleteSieveScript`](fluxmail_proto::Command::DeleteSieveScript).
    pub(super) fn delete_sieve_script(
        &self,
        _account: AccountId,
        _name: String,
    ) -> Result<(), Error> {
        Err(Error::Pending("DeleteSieveScript"))
    }

    /// [`Command::ActivateSieveScript`](fluxmail_proto::Command::ActivateSieveScript).
    pub(super) fn activate_sieve_script(
        &self,
        _account: AccountId,
        _name: Option<String>,
    ) -> Result<(), Error> {
        Err(Error::Pending("ActivateSieveScript"))
    }
}
