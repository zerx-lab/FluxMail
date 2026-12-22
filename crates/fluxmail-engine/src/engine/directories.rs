//! LDAP directories: the ones a person added, searching them for
//! correspondents, and finding the S/MIME certificates they hold for an
//! address, to keep the one a person chose so mail can be encrypted to it.

use std::collections::HashSet;

use fluxmail_proto::{
    CryptoScheme, Directory, DirectoryEntry, DirectorySearch, DiscoveredCertificate, Event,
    KeyOrigin, NewDirectory, Security,
};

use super::Engine;
use super::keys::{Lookup, announce_keys, keep_key};
use super::trust::plain_address;
use crate::driver::credentials::{check_client_certificate, check_server, client_certificate};
use crate::shared::Shared;
use crate::{
    ClientCertificate, DirectoryAuth, DirectoryFields, DirectoryQuery, DirectoryRecord, Error,
    KeyMaterial, RemoteError, SecretSlot,
};

/// How long a directory's name or base may be.
const MAX_TEXT: usize = 512;
/// The most entries a directory may be asked for in one search.
const MAX_RESULT_LIMIT: u32 = 10_000;
/// The most extra attributes a directory may ask for.
const MAX_ATTRIBUTES: usize = 16;
/// How long an attribute description may be.
const MAX_ATTRIBUTE: usize = 64;

impl Engine {
    pub(super) fn directories(&self) -> Result<Vec<Directory>, Error> {
        Ok(self.shared.lock()?.directories()?)
    }

    pub(super) fn add_directory(&self, new: NewDirectory) -> Result<(), Error> {
        let shared = &self.shared;
        let fields = checked(shared, &new)?;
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
        // Not held while asking: a certificate login reads the key store.
        let directories = self.shared.lock()?.directories()?;
        for directory in directories {
            match ask(&self.shared, &directory, &DirectoryQuery::Text(query)) {
                Ok(records) => {
                    answered = true;
                    for record in records {
                        for address in &record.addresses {
                            let address = address.trim().to_lowercase();
                            if address.is_empty() || !seen.insert((directory.id, address.clone())) {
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

    /// The usable S/MIME certificates the directories hold for `address`.
    /// Keeps nothing.
    pub(super) fn discover_certificates(
        &self,
        address: &str,
    ) -> Result<Vec<DiscoveredCertificate>, Error> {
        let mut certificates: Vec<DiscoveredCertificate> = Vec::new();
        for (security, material) in self.certificates_for(&plain_address(address)?)? {
            let encrypted = security != Security::Plain;
            // Several directories may hold the same one: any that is
            // reached over TLS vouches for the answer.
            if let Some(known) = certificates
                .iter_mut()
                .find(|known| known.fingerprint == material.fingerprint)
            {
                known.encrypted |= encrypted;
                continue;
            }
            certificates.push(DiscoveredCertificate {
                fingerprint: material.fingerprint,
                subject: material.names.into_iter().next().unwrap_or_default(),
                addresses: material.addresses,
                not_before: material.created,
                not_after: material.expires,
                encrypted,
            });
        }
        Ok(certificates)
    }

    /// Looks `address` up again and keeps the certificate with
    /// `fingerprint`, the one the person was shown; never another.
    pub(super) fn import_discovered_certificate(
        &self,
        address: &str,
        fingerprint: &str,
    ) -> Result<(), Error> {
        let shared = &self.shared;
        let address = plain_address(address)?;
        let Some((_, material)) = self
            .certificates_for(&address)?
            .into_iter()
            .find(|(_, material)| material.fingerprint == fingerprint)
        else {
            return Err(Error::DirectoryCertificateNotFound(address));
        };
        let _serial = shared.key_changes.lock().map_err(|_| Error::Poisoned)?;
        let held = shared
            .lock()?
            .key_by_fingerprint(CryptoScheme::Smime, &material.fingerprint)?
            .is_some();
        if !held {
            keep_key(shared, material, None, KeyOrigin::Directory)?;
            announce_keys(&shared.lock()?)?;
        }
        Ok(())
    }

    /// The certificates the directories hold for `address`, for that
    /// address, valid now and not revoked, each with how its directory was
    /// reached. A directory that does not answer is skipped, unless none
    /// answers.
    fn certificates_for(&self, address: &str) -> Result<Vec<(Security, KeyMaterial)>, Error> {
        let shared = &self.shared;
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
            match ask(shared, directory, &DirectoryQuery::Address(address)) {
                Ok(records) => {
                    answered = true;
                    found.extend(
                        usable_certificates(shared, address, records, now)
                            .into_iter()
                            .map(|material| (directory.security, material)),
                    );
                }
                Err(error) => {
                    log::warn!("directory {} did not answer: {error}", directory.name);
                    failure = Some(error);
                }
            }
        }
        match failure {
            Some(error) if !answered => Err(error.into()),
            _ => Ok(found),
        }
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
) -> Vec<KeyMaterial> {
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
                let current =
                    material.created <= now && material.expires.is_none_or(|end| end > now);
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
                // The log names no address: it may be a `Bcc` recipient's.
                match shared
                    .crypto
                    .certificate_revocation(&material.public, &lookup)
                {
                    Ok(crate::Revocation::Revoked(why)) => {
                        log::warn!("skipped a directory certificate: it {why}");
                    }
                    Ok(_) => usable.push(material),
                    Err(error) => {
                        log::warn!("cannot check a directory certificate: {error}");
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
    let refused =
        |error: Error| RemoteError::new(crate::RemoteErrorKind::Rejected, error.to_string());
    if let Some(key) = directory.client_certificate {
        let (certificates, private_key) = client_certificate(shared, key).map_err(refused)?;
        let auth = DirectoryAuth::Certificate(ClientCertificate {
            certificates: &certificates,
            private_key: &private_key,
        });
        return shared.directory.search(directory, auth, query);
    }
    let password = if directory.bind_dn.is_some() {
        shared
            .secrets
            .get(SecretSlot::DirectoryPassword(directory.id))
            .map_err(|error| refused(error.into()))?
    } else {
        None
    };
    // A bind DN whose password is gone is not an anonymous directory: the
    // connector refuses it.
    let auth = match (&directory.bind_dn, &password) {
        (None, _) => DirectoryAuth::Anonymous,
        (Some(_), Some(password)) => DirectoryAuth::Password(password),
        (Some(_), None) => {
            return Err(RemoteError::new(
                crate::RemoteErrorKind::Rejected,
                "the directory's bind password is not stored",
            ));
        }
    };
    shared.directory.search(directory, auth, query)
}

fn announce(shared: &Shared) -> Result<(), Error> {
    let storage = shared.lock()?;
    storage.publish(Event::DirectoriesChanged(storage.directories()?));
    Ok(())
}

/// What a directory needs before it is kept: a host and port a connection
/// can use, a name, a base to search from, a login or client certificate
/// only over an encrypted connection, and search settings the connector can
/// act on.
fn checked(shared: &Shared, new: &NewDirectory) -> Result<DirectoryFields, Error> {
    check_server(&new.host, new.port)?;
    let name = new.name.trim();
    let base = new.base_dn.trim();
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
    if new.login.is_some() && new.client_certificate.is_some() {
        return Err(Error::InvalidDirectory(
            "a directory binds with a login or with a client certificate, not both".to_owned(),
        ));
    }
    if new.client_certificate.is_some() && new.security == Security::Plain {
        return Err(Error::InvalidDirectory(
            "a client certificate needs TLS or STARTTLS: it is never offered unencrypted"
                .to_owned(),
        ));
    }
    if let Some(key) = new.client_certificate {
        let held = shared.lock()?.key(key)?.ok_or(Error::KeyNotFound(key))?;
        check_client_certificate(&held.info)?;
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
        client_certificate: new.client_certificate,
        search: checked_search(&new.search)?,
    })
}

fn plain(text: &str) -> bool {
    text.chars().all(|ch| !ch.is_control())
}

/// The search settings, trimmed and with what no directory could act on
/// refused: a limit of zero or beyond [`MAX_RESULT_LIMIT`], a filter that
/// has no `%s` or whose parentheses do not balance, and attribute
/// descriptions that are not names, object identifiers or either with
/// options.
fn checked_search(search: &DirectorySearch) -> Result<DirectorySearch, Error> {
    let invalid = |message: &str| Err(Error::InvalidDirectory(message.to_owned()));
    if let Some(limit) = search.result_limit
        && !(1..=MAX_RESULT_LIMIT).contains(&limit)
    {
        return invalid("the result limit must be between 1 and 10000");
    }
    let filter = match search.filter.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(filter) => {
            if filter.chars().count() > MAX_TEXT || !plain(filter) {
                return invalid("the search filter is too long or contains control characters");
            }
            if !filter.contains("%s") {
                return invalid("the search filter must contain %s where the search text goes");
            }
            if !is_parenthesized(filter) {
                return invalid(
                    "the search filter must be one parenthesized RFC 4515 filter, such as (mail=%s)",
                );
            }
            Some(filter.to_owned())
        }
    };
    if search.attributes.len() > MAX_ATTRIBUTES {
        return invalid("too many extra attributes");
    }
    let mut attributes: Vec<String> = Vec::new();
    for attribute in &search.attributes {
        let attribute = attribute.trim();
        let valid = !attribute.is_empty()
            && attribute.len() <= MAX_ATTRIBUTE
            && attribute.starts_with(|ch: char| ch.is_ascii_alphanumeric())
            && attribute
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | ';' | '_'));
        if !valid {
            return invalid("an extra attribute is not an LDAP attribute description");
        }
        if !attributes
            .iter()
            .any(|known| known.eq_ignore_ascii_case(attribute))
        {
            attributes.push(attribute.to_owned());
        }
    }
    Ok(DirectorySearch {
        result_limit: search.result_limit,
        filter,
        attributes,
    })
}

/// Whether `filter` is one parenthesized group: it starts with `(`, and the
/// `)` that closes it is the last character (`\28` and `\29` are escapes,
/// not parentheses).
fn is_parenthesized(filter: &str) -> bool {
    let mut depth = 0_u32;
    for (index, ch) in filter.char_indices() {
        match ch {
            '(' => depth = depth.saturating_add(1),
            ')' => match depth.checked_sub(1) {
                Some(0) => return index.saturating_add(1) == filter.len(),
                Some(rest) => depth = rest,
                None => return false,
            },
            _ if depth == 0 => return false,
            _ => {}
        }
    }
    false
}
