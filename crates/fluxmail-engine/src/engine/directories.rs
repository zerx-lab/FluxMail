//! LDAP directories: the ones a person added, searching them for
//! correspondents, and keeping the S/MIME certificates they hold for an
//! address so mail to it can be encrypted.

use std::collections::HashSet;

use fluxmail_proto::{
    CryptoScheme, Directory, DirectoryEntry, Event, KeyOrigin, NewDirectory, Security,
};

use super::Engine;
use super::keys::{Lookup, announce_keys, keep_key};
use super::trust::plain_address;
use crate::driver::credentials::check_server;
use crate::shared::Shared;
use crate::{DirectoryFields, DirectoryQuery, DirectoryRecord, Error, RemoteError, SecretSlot};

/// How long a directory's name or base may be.
const MAX_TEXT: usize = 512;

impl Engine {
    pub(super) fn directories(&self) -> Result<Vec<Directory>, Error> {
        Ok(self.shared.lock()?.directories()?)
    }

    pub(super) fn add_directory(&self, new: NewDirectory) -> Result<(), Error> {
        let shared = &self.shared;
        let fields = checked(&new)?;
        let directory = shared.lock()?.insert_directory(&fields)?;
        if let Some(login) = &new.login {
            let slot = SecretSlot::DirectoryPassword(directory.id);
            if let Err(error) = shared.secrets.set(slot, &login.password) {
                // A directory that binds without its password would fail
                // every search: keep neither.
                if let Err(undo) = shared.lock()?.delete_directory(directory.id) {
                    log::warn!("cannot undo adding directory {}: {undo}", directory.id);
                }
                return Err(error.into());
            }
        }
        announce(shared)
    }

    pub(super) fn remove_directory(&self, id: fluxmail_proto::DirectoryId) -> Result<(), Error> {
        let shared = &self.shared;
        if !shared.lock()?.delete_directory(id)? {
            return Err(Error::DirectoryNotFound(id));
        }
        if let Err(error) = shared.secrets.delete(SecretSlot::DirectoryPassword(id)) {
            log::warn!("cannot delete the bind password of directory {id}: {error}");
        }
        announce(shared)
    }

    /// People whose name or address contains `query`, from every directory
    /// that answers. A directory that does not is skipped, unless none
    /// answers.
    pub(super) fn directory_search(&self, query: &str) -> Result<Vec<DirectoryEntry>, Error> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        let mut answered = false;
        let mut failure: Option<RemoteError> = None;
        for directory in self.shared.lock()?.directories()? {
            match ask(&self.shared, &directory, &DirectoryQuery::Text(query)) {
                Ok(records) => {
                    answered = true;
                    for record in records {
                        for address in &record.addresses {
                            let address = address.trim().to_lowercase();
                            if address.is_empty() || !seen.insert((directory.id, address.clone()))
                            {
                                continue;
                            }
                            entries.push(DirectoryEntry {
                                directory: directory.id,
                                name: record.name.clone(),
                                address,
                            });
                        }
                    }
                }
                Err(error) => {
                    log::warn!("directory {} did not answer: {error}", directory.name);
                    failure = Some(error);
                }
            }
        }
        match failure {
            Some(error) if !answered => Err(error.into()),
            _ => Ok(entries),
        }
    }

    /// Keeps the usable S/MIME certificates the directories hold for
    /// `address`: ones for that address, valid now and not revoked.
    pub(super) fn discover_certificate(&self, address: &str) -> Result<(), Error> {
        let shared = &self.shared;
        let address = plain_address(address)?;
        let directories = shared.lock()?.directories()?;
        if directories.is_empty() {
            return Err(Error::InvalidDirectory(
                "no directory is configured".to_owned(),
            ));
        }
        let now = shared.clock.now();
        let mut found = Vec::new();
        let mut answered = false;
        let mut failure: Option<RemoteError> = None;
        for directory in &directories {
            match ask(shared, directory, &DirectoryQuery::Address(&address)) {
                Ok(records) => {
                    answered = true;
                    found.extend(usable_certificates(shared, &address, records, now));
                }
                Err(error) => {
                    log::warn!("directory {} did not answer: {error}", directory.name);
                    failure = Some(error);
                }
            }
        }
        if found.is_empty() {
            return match failure {
                Some(error) if !answered => Err(error.into()),
                _ => Err(Error::DirectoryCertificateNotFound(address)),
            };
        }
        let _serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
        let mut kept = false;
        for material in found {
            let held = shared
                .lock()?
                .key_by_fingerprint(CryptoScheme::Smime, &material.fingerprint)?
                .is_some();
            if !held {
                keep_key(shared, material, None, KeyOrigin::Directory)?;
                kept = true;
            }
        }
        if kept {
            announce_keys(&shared.lock()?)?;
        }
        Ok(())
    }
}

/// The certificates of `records` that are for `address`, valid at `now` and
/// not revoked. A certificate that is unreadable, for somebody else or
/// expired is skipped, and so is a revoked one; one whose revocation cannot
/// be asked is kept.
fn usable_certificates(
    shared: &Shared,
    address: &str,
    records: Vec<DirectoryRecord>,
    now: i64,
) -> Vec<crate::KeyMaterial> {
    let lookup = Lookup::unscoped(shared);
    let mut usable = Vec::new();
    for record in records {
        if !record
            .addresses
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(address))
        {
            continue;
        }
        for blob in &record.certificates {
            let materials = match shared.crypto.import(blob, None) {
                Ok(materials) => materials,
                Err(error) => {
                    log::warn!("a directory certificate is unreadable: {error}");
                    continue;
                }
            };
            for material in materials {
                let current = material.created <= now && material.expires.is_none_or(|end| end > now);
                let for_address = material
                    .addresses
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(address));
                if material.scheme != CryptoScheme::Smime
                    || material.secret.is_some()
                    || !current
                    || !for_address
                {
                    continue;
                }
                match shared.crypto.certificate_revocation(&material.public, &lookup) {
                    Ok(crate::Revocation::Revoked(why)) => {
                        log::warn!("a directory certificate for {address} {why}: skipped");
                    }
                    Ok(_) => usable.push(material),
                    Err(error) => {
                        log::warn!("cannot check a directory certificate for {address}: {error}");
                        usable.push(material);
                    }
                }
            }
        }
    }
    usable
}

fn ask(
    shared: &Shared,
    directory: &Directory,
    query: &DirectoryQuery<'_>,
) -> Result<Vec<DirectoryRecord>, RemoteError> {
    let password = if directory.bind_dn.is_some() {
        shared
            .secrets
            .get(SecretSlot::DirectoryPassword(directory.id))
            .map_err(|error| RemoteError::new(crate::RemoteErrorKind::Rejected, error.to_string()))?
    } else {
        None
    };
    shared
        .directory
        .search(directory, password.as_deref(), query)
}

fn announce(shared: &Shared) -> Result<(), Error> {
    let storage = shared.lock()?;
    storage.publish(Event::DirectoriesChanged(storage.directories()?));
    Ok(())
}

/// What a directory needs before it is kept: a host and port a connection
/// can use, a name, a base to search from, and a login only over an
/// encrypted connection.
fn checked(new: &NewDirectory) -> Result<DirectoryFields, Error> {
    check_server(&new.host, new.port)?;
    let name = new.name.trim();
    let base = new.base_dn.trim();
    let plain = |text: &str| text.chars().all(|ch| !ch.is_control());
    if name.is_empty() || name.chars().count() > MAX_TEXT || !plain(name) {
        return Err(Error::InvalidDirectory(
            "the directory's name is empty, too long or contains control characters".to_owned(),
        ));
    }
    if base.is_empty() || base.chars().count() > MAX_TEXT || !plain(base) {
        return Err(Error::InvalidDirectory(
            "the base DN is empty, too long or contains control characters".to_owned(),
        ));
    }
    let bind_dn = match &new.login {
        Some(login) => {
            let dn = login.dn.trim();
            if dn.is_empty() || dn.chars().count() > MAX_TEXT || !plain(dn) {
                return Err(Error::InvalidDirectory(
                    "the bind DN is empty, too long or contains control characters".to_owned(),
                ));
            }
            if login.password.is_empty() {
                return Err(Error::EmptyPassword);
            }
            if new.security == Security::Plain {
                return Err(Error::InvalidDirectory(
                    "a directory login needs TLS or STARTTLS: the password is never sent unencrypted"
                        .to_owned(),
                ));
            }
            Some(dn.to_owned())
        }
        None => None,
    };
    Ok(DirectoryFields {
        name: name.to_owned(),
        host: new.host.trim().to_owned(),
        port: new.port,
        security: new.security,
        base_dn: base.to_owned(),
        bind_dn,
    })
}
