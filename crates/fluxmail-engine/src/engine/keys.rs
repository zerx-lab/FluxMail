//! Encryption keys and certificates: OpenPGP and S/MIME.
//!
//! Not implemented yet. Each method below answers one proto command or
//! query and is filled in with the [`Crypto`](crate::Crypto) engine and the
//! key storage in [`Storage`](crate::Storage).

use fluxmail_proto::{AccountId, KeyId, KeyImport, KeyInfo};

use super::Engine;
use crate::Error;

impl Engine {
    /// [`Query::Keys`](fluxmail_proto::Query::Keys).
    pub(super) fn keys(&self) -> Result<Vec<KeyInfo>, Error> {
        Err(Error::Pending("Keys"))
    }

    /// [`Query::ExportKey`](fluxmail_proto::Query::ExportKey).
    pub(super) fn export_key(&self, _id: KeyId) -> Result<String, Error> {
        Err(Error::Pending("ExportKey"))
    }

    /// [`Command::ImportKey`](fluxmail_proto::Command::ImportKey).
    pub(super) fn import_key(&self, _import: KeyImport) -> Result<(), Error> {
        Err(Error::Pending("ImportKey"))
    }

    /// [`Command::GenerateKey`](fluxmail_proto::Command::GenerateKey).
    pub(super) fn generate_key(&self, _account: AccountId) -> Result<(), Error> {
        Err(Error::Pending("GenerateKey"))
    }

    /// [`Command::RemoveKey`](fluxmail_proto::Command::RemoveKey).
    pub(super) fn remove_key(&self, _id: KeyId) -> Result<(), Error> {
        Err(Error::Pending("RemoveKey"))
    }
}
