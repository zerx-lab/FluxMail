//! The settings backup: one JSON file with a format version that holds what
//! a person set up, and its restore.
//!
//! What is in it: every account with its server settings, name, identities,
//! rules and automatic reply, junk filter switch and proxy route; the global
//! proxy and network options, trusted authorities and pins; the S/MIME trust;
//! local contacts and contact groups, and the addresses removed from the
//! collected contacts; saved searches; public keys and certificates with
//! their verification; and which folders announce new mail.
//!
//! What is never in it: a password, an API token or an OAuth grant (the
//! person enters those again after a restore), a proxy's password, mail. A
//! secret key is in it only when the caller gives a passphrase, protected by
//! that passphrase.
//!
//! Folders are named by their path, not their id, so a backup restores on
//! another device. A restore only adds: what the engine has is never
//! replaced, except that an account the restore creates takes its
//! identities as the backup has them. A key is verified when it was in the
//! backup or is here, and one held without its secret part gets it.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_proto::{
    Account, AccountId, Auth, BackupExport, BackupIssue, BackupItem, BackupReason, Bytes,
    CertificatePin, Contact, ContactFields, EmailAddress, Event, Failure, Identity, IdentityFields,
    IdentityId, KeywordHue, MailboxId, NewAccount, NewProxy, NewProxyRoute, PinKind, Proxy,
    ProxyKind, ProxyLogin, ProxyMode, ProxyRoute, RestoreReport, RestoredAccount,
    RestoredAccountOutcome, RevocationPolicy, Rule, RuleAction, Search, SearchScope,
    SenderDecision, SenderPolicies, ServerSettings, TagId, TrustedCertificate, Vacation,
    sender_key,
};
use serde::{Deserialize, Serialize};

use super::contacts::{normalize, own_addresses};
use super::{Engine, notify};
use crate::crypto::{CryptoError, KeyMaterial};
use crate::vcard::member_key;
use crate::{
    AuthError, AuthErrorKind, Error, SecretSlot, Storage, StorageError, StoredContact, driver,
};

/// The version of the file layout [`export_backup`](Engine::export_backup)
/// writes. A restore reads this version and every older one.
const FORMAT: u32 = 1;

#[cfg(test)]
mod tests;

#[derive(Serialize, Deserialize)]
struct Backup {
    format: u32,
    #[serde(default)]
    accounts: Vec<AccountBackup>,
    #[serde(default)]
    contacts: Vec<ContactBackup>,
    #[serde(default)]
    contact_groups: Vec<ContactGroupBackup>,
    /// Lowercase addresses removed from the collected contacts.
    #[serde(default)]
    forgotten: Vec<String>,
    #[serde(default)]
    tags: Vec<TagBackup>,
    #[serde(default)]
    saved_searches: Vec<SavedSearchBackup>,
    #[serde(default)]
    network: NetworkBackup,
    #[serde(default)]
    smime: SmimeBackup,
    #[serde(default)]
    keys: Vec<KeyBackup>,
    #[serde(default)]
    new_mail: NewMailBackup,
    /// The screening switch and the decisions about senders.
    #[serde(default)]
    senders: SenderPolicies,
}

/// Only the version, read first so that a file of a newer layout is refused
/// whatever else it holds.
#[derive(Deserialize)]
struct Version {
    format: u32,
}

#[derive(Serialize, Deserialize)]
struct AccountBackup {
    address: EmailAddress,
    display_name: String,
    #[serde(default)]
    settings: Option<ServerSettings>,
    /// Identities this device keeps; a server keeps its own.
    #[serde(default)]
    identities: Vec<IdentityFields>,
    #[serde(default)]
    rules: Option<Vec<Rule<Vec<String>>>>,
    #[serde(default)]
    vacation: Option<VacationBackup>,
    #[serde(default)]
    junk_filter: bool,
    #[serde(default)]
    proxy: Option<ProxyRoute>,
}

#[derive(Serialize, Deserialize)]
struct VacationBackup {
    /// With `identity` and `fcc` left empty: they are named below.
    vacation: Vacation,
    identity: Option<EmailAddress>,
    fcc: Option<Vec<String>>,
}

/// A specific sender or copy folder must never become the default just
/// because its counterpart is unavailable on one of the two devices.
impl VacationBackup {
    fn capture(
        vacation: Vacation,
        identities: &[Identity],
        paths: &HashMap<MailboxId, Vec<String>>,
    ) -> Result<Self, BackupReason> {
        let identity = vacation
            .identity
            .map(|id| {
                identities
                    .iter()
                    .find(|entry| entry.id == id)
                    .filter(|entry| reply_identity(identities, &entry.address) == Some(id))
                    .map(|entry| entry.address.clone())
                    .ok_or(BackupReason::Incomplete)
            })
            .transpose()?;
        let fcc = vacation
            .fcc
            .map(|id| paths.get(&id).cloned().ok_or(BackupReason::FolderMissing))
            .transpose()?;
        Ok(Self {
            vacation: Vacation {
                identity: None,
                fcc: None,
                ..vacation
            },
            identity,
            fcc,
        })
    }

    fn resolve(
        self,
        identities: &[Identity],
        folders: &HashMap<Vec<String>, MailboxId>,
    ) -> Result<Vacation, BackupReason> {
        if self.vacation.identity.is_some() || self.vacation.fcc.is_some() {
            return Err(BackupReason::Incomplete);
        }
        let identity = self
            .identity
            .map(|address| reply_identity(identities, &address).ok_or(BackupReason::Incomplete))
            .transpose()?;
        let fcc = self
            .fcc
            .map(|path| {
                folders
                    .get(&path)
                    .copied()
                    .ok_or(BackupReason::FolderMissing)
            })
            .transpose()?;
        Ok(Vacation {
            identity,
            fcc,
            ..self.vacation
        })
    }
}

fn reply_identity(identities: &[Identity], address: &EmailAddress) -> Option<IdentityId> {
    let mut found = identities.iter().filter(|entry| {
        entry
            .address
            .as_str()
            .eq_ignore_ascii_case(address.as_str())
    });
    let id = found.next()?.id;
    found.next().is_none().then_some(id)
}

#[derive(Serialize, Deserialize)]
struct ContactBackup {
    /// What a restore knows the contact by, however it was edited since.
    /// Older files have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uid: Option<String>,
    #[serde(flatten)]
    fields: ContactFields,
}

/// A contact group kept on this device.
#[derive(Serialize, Deserialize)]
struct ContactGroupBackup {
    name: String,
    /// The members in the backup, by their place in its `contacts`: here
    /// they can have other UIDs.
    #[serde(default)]
    contacts: Vec<usize>,
    /// The vCard keys of the others. Those an address book server keeps
    /// have the same UID on every device and join once they are synced.
    #[serde(default)]
    synced: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct TagBackup {
    id: TagId,
    name: String,
    color: KeywordHue,
}

#[derive(Serialize, Deserialize)]
struct SavedSearchBackup {
    name: String,
    search: Search,
    // Version 1 files without this field cannot identify device-local scopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<SearchBinding>,
}

#[derive(Serialize, Deserialize)]
struct SearchBinding {
    account: EmailAddress,
    path: Option<Vec<String>>,
}

#[derive(Default, Serialize, Deserialize)]
struct NetworkBackup {
    /// A proxy with a login is kept without its password.
    #[serde(default)]
    proxy: Option<Proxy>,
    #[serde(default)]
    mode: ProxyMode,
    #[serde(default)]
    bypass: Vec<String>,
    #[serde(default)]
    revocation: RevocationPolicy,
    /// PEM, one certificate each.
    #[serde(default)]
    authorities: Vec<String>,
    #[serde(default)]
    pins: Vec<CertificatePin>,
}

#[derive(Default, Serialize, Deserialize)]
struct SmimeBackup {
    #[serde(default)]
    authorities: Vec<String>,
    #[serde(default)]
    certificates: Vec<TrustedCertificate>,
}

#[derive(Serialize, Deserialize)]
struct KeyBackup {
    fingerprint: String,
    /// The account a secret key serves.
    #[serde(default)]
    account: Option<EmailAddress>,
    #[serde(default)]
    verified: bool,
    /// The public key (armored OpenPGP or PEM), or with `secret` the secret
    /// key export protected by the backup's passphrase.
    data: Bytes,
    #[serde(default)]
    secret: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct NewMailBackup {
    #[serde(default)]
    folders: Vec<FolderNotifyBackup>,
    #[serde(default)]
    vip: Vec<EmailAddress>,
}

#[derive(Serialize, Deserialize)]
struct FolderNotifyBackup {
    account: EmailAddress,
    path: Vec<String>,
    notify: bool,
}

/// A key of a backup with what it decoded to, once that was tried.
type OpenedKey = (KeyBackup, Option<Result<Vec<KeyMaterial>, Error>>);

impl Engine {
    pub(super) fn export_backup(
        &self,
        secret_key_passphrase: Option<&str>,
    ) -> Result<BackupExport, Error> {
        let mut issues = Vec::new();
        let accounts = self.shared.lock()?.accounts()?;
        let mut backup = Backup {
            format: FORMAT,
            accounts: Vec::with_capacity(accounts.len()),
            contacts: Vec::new(),
            contact_groups: Vec::new(),
            forgotten: Vec::new(),
            tags: Vec::new(),
            saved_searches: Vec::new(),
            network: NetworkBackup::default(),
            smime: SmimeBackup::default(),
            keys: Vec::new(),
            new_mail: NewMailBackup::default(),
            senders: self.sender_policies()?,
        };
        for account in &accounts {
            backup
                .accounts
                .push(self.backup_account(account, &mut issues)?);
        }
        {
            let storage = self.shared.lock()?;
            let mut places = HashMap::new();
            for stored in storage.contacts(&[])? {
                if is_local(&stored) && !stored.contact.collected {
                    places.insert(member_key(&stored.contact.uid), backup.contacts.len());
                    backup.contacts.push(ContactBackup {
                        uid: Some(stored.contact.uid),
                        fields: stored.contact.fields,
                    });
                }
            }
            for stored in storage.contact_groups()? {
                if !is_local(&stored) {
                    continue;
                }
                let mut group = ContactGroupBackup {
                    name: stored.contact.fields.name,
                    contacts: Vec::new(),
                    synced: Vec::new(),
                };
                for key in stored.members.unwrap_or_default() {
                    match places.get(&key) {
                        Some(place) => group.contacts.push(*place),
                        None => group.synced.push(key),
                    }
                }
                backup.contact_groups.push(group);
            }
            backup.forgotten = storage.forgotten_addresses()?;
            backup.tags = storage
                .tags()?
                .into_iter()
                .map(|tag| TagBackup {
                    id: tag.id,
                    name: tag.name,
                    color: tag.color,
                })
                .collect();
            let network = storage.network()?;
            backup.network = NetworkBackup {
                proxy: network.proxy,
                mode: network.options.mode,
                bypass: network.options.bypass,
                revocation: network.options.revocation,
                authorities: network
                    .authorities
                    .iter()
                    .map(|authority| pem_of(&authority.der))
                    .collect(),
                pins: network.pins,
            };
            let trust = storage.smime_trust()?;
            backup.smime = SmimeBackup {
                authorities: trust
                    .authorities
                    .iter()
                    .map(|authority| pem_of(&authority.der))
                    .collect(),
                certificates: trust.certificates,
            };
            (backup.new_mail, backup.saved_searches) = folder_backup(&*storage, &mut issues)?;
        }
        backup.keys = self.backup_keys(&accounts, secret_key_passphrase, &mut issues)?;
        let data = serde_json::to_vec_pretty(&backup)
            .map_err(|error| Error::InvalidBackup(error.to_string()))?;
        Ok(BackupExport {
            data: Bytes(data),
            issues,
        })
    }

    fn backup_account(
        &self,
        account: &Account,
        issues: &mut Vec<BackupIssue>,
    ) -> Result<AccountBackup, Error> {
        let id = account.id;
        let on_server = account
            .settings
            .as_ref()
            .is_some_and(driver::identities_on_server);
        let (identities, all_identities, junk_filter, proxy, paths) = {
            let storage = self.shared.lock()?;
            let all = storage.identities(Some(id))?;
            let local = if on_server {
                Vec::new()
            } else {
                all.iter()
                    .filter(|identity| identity.remote_id.is_none())
                    .map(|identity| IdentityFields {
                        name: identity.name.clone(),
                        address: identity.address.clone(),
                        reply_to: identity.reply_to.clone(),
                        signature: identity.signature.clone(),
                        signature_html: identity.signature_html.clone(),
                        is_default: identity.is_default,
                        signature_position: identity.signature_position,
                    })
                    .collect()
            };
            let junk_filter = storage.junk_filter(id, &[])?.enabled;
            let proxy = storage
                .network()?
                .account_proxies
                .into_iter()
                .find(|entry| entry.account == id)
                .map(|entry| entry.route);
            let paths: HashMap<_, _> = rule_folders(&*storage, id)?
                .into_iter()
                .map(|(path, id)| (id, path))
                .collect();
            (local, all, junk_filter, proxy, paths)
        };
        let mut rules = None;
        let mut vacation = None;
        if account.settings.is_some() {
            match self.rules(id) {
                Ok(set) if set.editable => {
                    rules = map_rule_set(
                        set.rules,
                        |folder| paths.get(&folder).cloned(),
                        &account.address,
                        issues,
                    );
                }
                Ok(set) if set.rules.is_empty() => {}
                Ok(_) => issues.push(
                    BackupIssue::new(BackupItem::Rules, BackupReason::ServerManaged)
                        .of(&account.address),
                ),
                Err(error) => leave_out(
                    &error,
                    issues,
                    failed(BackupItem::Rules).of(&account.address),
                ),
            }
            match self.vacation(id) {
                Ok(reply) if reply != Vacation::default() => {
                    match VacationBackup::capture(reply, &all_identities, &paths) {
                        Ok(backup) => vacation = Some(backup),
                        Err(reason) => issues.push(
                            BackupIssue::new(BackupItem::AutomaticReply, reason)
                                .of(&account.address),
                        ),
                    }
                }
                Ok(_) => {}
                Err(error) => leave_out(
                    &error,
                    issues,
                    failed(BackupItem::AutomaticReply).of(&account.address),
                ),
            }
        }
        Ok(AccountBackup {
            address: account.address.clone(),
            display_name: account.display_name.clone(),
            settings: account.settings.clone(),
            identities,
            rules,
            vacation,
            junk_filter,
            proxy,
        })
    }

    fn backup_keys(
        &self,
        accounts: &[Account],
        passphrase: Option<&str>,
        issues: &mut Vec<BackupIssue>,
    ) -> Result<Vec<KeyBackup>, Error> {
        let keys = self.shared.lock()?.keys()?;
        let mut out = Vec::with_capacity(keys.len());
        for key in keys.into_iter().filter(|key| !key.pending) {
            let account = key.account.and_then(|id| {
                accounts
                    .iter()
                    .find(|account| account.id == id)
                    .map(|account| account.address.clone())
            });
            let verified = key.verification.is_verified();
            let mut secret = None;
            if !backup_key_allowed(key.secret, key.account.is_some(), account.is_some()) {
                issues.push(
                    BackupIssue::new(BackupItem::Key, BackupReason::AccountMissing)
                        .named(&key.fingerprint),
                );
            } else if key.secret
                && let Some(passphrase) = passphrase
            {
                match self.export_secret_key(key.id, passphrase) {
                    Ok(export) => secret = Some(export.data),
                    Err(error) => {
                        let reason = match &error {
                            Error::Crypto(CryptoError::PassphraseRequired) => {
                                BackupReason::KeyLocked
                            }
                            _ => BackupReason::Failed,
                        };
                        leave_out(
                            &error,
                            issues,
                            BackupIssue::new(BackupItem::Key, reason).named(&key.fingerprint),
                        );
                    }
                }
            }
            let (data, is_secret) = match secret {
                Some(data) => (data, true),
                None => match self.export_key(key.id) {
                    Ok(text) => (Bytes(text.into_bytes()), false),
                    Err(error) => {
                        leave_out(
                            &error,
                            issues,
                            failed(BackupItem::Key).named(&key.fingerprint),
                        );
                        continue;
                    }
                },
            };
            out.push(KeyBackup {
                fingerprint: key.fingerprint,
                account,
                verified,
                data,
                secret: is_secret,
            });
        }
        Ok(out)
    }

    pub(super) fn restore_backup(
        &self,
        request: Option<Bytes>,
        data: &[u8],
        secret_key_passphrase: Option<&str>,
    ) -> Result<(), Error> {
        if request
            .as_ref()
            .is_some_and(|id| id.len() != RestoreReport::REQUEST_BYTES)
        {
            return Err(Error::InvalidBackup(
                "invalid restore request id".to_owned(),
            ));
        }
        let version: Version = serde_json::from_slice(data)
            .map_err(|error| Error::InvalidBackup(error.to_string()))?;
        if !backup_format_supported(version.format) {
            return Err(Error::BackupTooNew {
                found: version.format,
                supported: FORMAT,
            });
        }
        let mut backup: Backup = serde_json::from_slice(data)
            .map_err(|error| Error::InvalidBackup(error.to_string()))?;
        // Before anything is written: a wrong passphrase restores nothing.
        let keys = self.open_keys(std::mem::take(&mut backup.keys), secret_key_passphrase)?;
        let mut report = RestoreReport {
            request,
            ..RestoreReport::default()
        };
        // From here on things are written, and the report has to say which.
        if let Err(error) = self.restore_parts(backup, keys, &mut report) {
            log::warn!("a restore stopped midway: {error}");
            report.failure = Some(Failure::from(error));
        }
        self.shared.lock()?.publish(Event::BackupRestored(report));
        Ok(())
    }

    /// Applies the backup part by part, each noted in `report` once it is
    /// done.
    fn restore_parts(
        &self,
        backup: Backup,
        keys: Vec<OpenedKey>,
        report: &mut RestoreReport,
    ) -> Result<(), Error> {
        // Before the accounts, whose workers start collecting at once.
        self.restore_forgotten(&backup.forgotten)?;
        for entry in backup.accounts {
            self.restore_account(entry, report)?;
        }
        let members = self.restore_contacts(backup.contacts, report)?;
        self.restore_contact_groups(backup.contact_groups, &members, &mut report.issues)?;
        let restored_tags = self.restore_tags(backup.tags, &mut report.issues)?;
        for mut saved in backup.saved_searches {
            if let Some(tag) = saved.search.criteria.tag {
                match restored_tags.get(&tag) {
                    Some(mapped) => saved.search.criteria.tag = Some(*mapped),
                    None => {
                        report.issues.push(
                            BackupIssue::new(BackupItem::SavedSearch, BackupReason::Incomplete)
                                .named(saved.name),
                        );
                        continue;
                    }
                }
            }
            let scope = saved.search.scope;
            let local = matches!(scope, SearchScope::Account(_) | SearchScope::Mailbox(_));
            let (resolved, reason) = match saved.binding {
                Some(binding) if local => match self.resolve_search_binding(scope, binding)? {
                    Ok(scope) => (Some(scope), BackupReason::Incomplete),
                    Err(reason) => (None, reason),
                },
                _ => (None, BackupReason::Incomplete),
            };
            let Some(scope) = restored_scope(scope, local, resolved) else {
                report
                    .issues
                    .push(BackupIssue::new(BackupItem::SavedSearch, reason).named(saved.name));
                continue;
            };
            saved.search.scope = scope;
            match self.add_saved_search(&saved.name, saved.search) {
                Ok(()) => report.saved_searches = report.saved_searches.saturating_add(1),
                // A name already taken is kept as it is.
                Err(Error::SavedSearchExists(_)) => {}
                Err(error) => leave_out(
                    &error,
                    &mut report.issues,
                    failed(BackupItem::SavedSearch).named(saved.name),
                ),
            }
        }
        self.restore_network(backup.network, &mut report.issues)?;
        self.restore_smime(backup.smime, &mut report.issues);
        self.restore_keys(keys, report)?;
        self.restore_new_mail(backup.new_mail, &mut report.issues)?;
        self.restore_senders(backup.senders)
    }

    /// Decodes the backup's secret keys, when there is a passphrase to try.
    fn open_keys(
        &self,
        keys: Vec<KeyBackup>,
        passphrase: Option<&str>,
    ) -> Result<Vec<OpenedKey>, Error> {
        keys.into_iter()
            .map(|key| {
                let Some(passphrase) = passphrase.filter(|_| key.secret) else {
                    return Ok((key, None));
                };
                match self.shared.crypto.import(&key.data.0, Some(passphrase)) {
                    Err(CryptoError::WrongPassphrase | CryptoError::PassphraseRequired) => {
                        Err(Error::BackupPassphrase)
                    }
                    decoded => Ok((key, Some(decoded.map_err(Error::from)))),
                }
            })
            .collect()
    }

    /// Restores the tag registry, reusing a tag that already exists by name,
    /// and returns the backup's tag ids mapped to the ids here.
    fn restore_tags(
        &self,
        tags: Vec<TagBackup>,
        issues: &mut Vec<BackupIssue>,
    ) -> Result<HashMap<TagId, TagId>, Error> {
        let mut storage = self.shared.lock()?;
        let mut map = HashMap::new();
        let mut added = false;
        for tag in tags {
            let restored = match storage.insert_tag(&tag.name, tag.color) {
                Ok(inserted) => {
                    added = true;
                    inserted
                }
                Err(StorageError::Duplicate) => {
                    let Some(existing) = storage
                        .tags()?
                        .into_iter()
                        .find(|held| held.name.eq_ignore_ascii_case(&tag.name))
                    else {
                        issues.push(failed(BackupItem::Tag).named(tag.name));
                        continue;
                    };
                    existing
                }
                Err(error) => return Err(error.into()),
            };
            map.insert(tag.id, restored.id);
        }
        if added {
            let now = storage.tags()?;
            storage.publish(Event::TagsChanged(now));
        }
        Ok(map)
    }

    /// The search's account or folder as it is here, or why there is none.
    fn resolve_search_binding(
        &self,
        scope: SearchScope,
        binding: SearchBinding,
    ) -> Result<Result<SearchScope, BackupReason>, Error> {
        let Some(account) = self.account_with_address(&binding.account)? else {
            return Ok(Err(BackupReason::AccountMissing));
        };
        Ok(match (scope, binding.path) {
            (SearchScope::Account(_), None) => Ok(SearchScope::Account(account.id)),
            (SearchScope::Mailbox(_), Some(path)) => self
                .shared
                .lock()?
                .mailboxes(Some(account.id))?
                .into_iter()
                .find(|stored| stored.mailbox.path == path)
                .map(|stored| SearchScope::Mailbox(stored.mailbox.id))
                .ok_or(BackupReason::FolderMissing),
            _ => Err(BackupReason::Incomplete),
        })
    }

    fn restore_account(
        &self,
        entry: AccountBackup,
        report: &mut RestoreReport,
    ) -> Result<(), Error> {
        let (account, outcome) = match self.account_with_address(&entry.address)? {
            Some(account) => (account, RestoredAccountOutcome::Kept),
            None => {
                self.add_account(NewAccount {
                    display_name: entry.display_name.clone(),
                    address: entry.address.clone(),
                })?;
                let account = self.account_with_address(&entry.address)?.ok_or_else(|| {
                    Error::InvalidBackup(format!("the account {} was not stored", entry.address))
                })?;
                (account, RestoredAccountOutcome::Added)
            }
        };
        // It is here now, even if one of its settings stops the restore.
        report.accounts.push(RestoredAccount {
            address: entry.address.clone(),
            outcome,
            needs_credentials: outcome == RestoredAccountOutcome::Added && entry.settings.is_some(),
        });
        let needs_credentials =
            self.restore_account_settings(account, outcome, entry, &mut report.issues)?;
        if let Some(restored) = report.accounts.last_mut() {
            restored.needs_credentials = needs_credentials;
        }
        Ok(())
    }

    /// Returns whether the account needs its password or sign-in again.
    fn restore_account_settings(
        &self,
        account: Account,
        outcome: RestoredAccountOutcome,
        entry: AccountBackup,
        issues: &mut Vec<BackupIssue>,
    ) -> Result<bool, Error> {
        let refused = |item| failed(item).of(&entry.address);
        let id = account.id;
        let mut settings = account.settings;
        if settings.is_none()
            && let Some(wanted) = entry.settings
        {
            let stored = check_settings(&wanted)
                .and_then(|()| self.store_settings(id, &wanted, &[]))
                .and_then(|stored| {
                    if stored {
                        Ok(())
                    } else {
                        Err(Error::AccountNotFound(id))
                    }
                });
            if note(stored, issues, refused(BackupItem::ServerSettings)).is_some() {
                settings = Some(wanted);
            }
        }
        let on_server = settings.as_ref().is_some_and(driver::identities_on_server);
        if !on_server {
            let current = self.shared.lock()?.identities(Some(id))?;
            for fields in entry.identities {
                let existing = current.iter().find(|identity| {
                    identity
                        .address
                        .as_str()
                        .eq_ignore_ascii_case(fields.address.as_str())
                });
                let done = match backup_identity_action(
                    outcome == RestoredAccountOutcome::Added,
                    existing.map(|identity| identity.id),
                ) {
                    BackupIdentityAction::Update(id) => self.update_identity(id, fields),
                    BackupIdentityAction::Keep => Ok(()),
                    BackupIdentityAction::Add => self.add_identity(
                        id,
                        IdentityFields {
                            // An account that was here keeps its default.
                            is_default: fields.is_default
                                && outcome == RestoredAccountOutcome::Added,
                            ..fields
                        },
                    ),
                };
                note(done, issues, refused(BackupItem::Identity));
            }
        }
        if settings.is_some() {
            self.restore_rules(id, &entry.address, entry.rules, entry.vacation, issues)?;
        }
        if entry.junk_filter {
            note(
                self.set_junk_filter(id, true),
                issues,
                refused(BackupItem::JunkFilter),
            );
        }
        if let Some(route) = entry.proxy {
            let routed = self
                .shared
                .lock()?
                .network()?
                .account_proxies
                .iter()
                .any(|known| known.account == id);
            if !routed {
                match new_route(route) {
                    Some(route) => {
                        note(
                            self.set_account_proxy(id, Some(route)),
                            issues,
                            refused(BackupItem::AccountProxy),
                        );
                    }
                    None => issues.push(
                        BackupIssue::new(BackupItem::AccountProxy, BackupReason::PasswordNeeded)
                            .of(&entry.address),
                    ),
                }
            }
        }
        let slot = match settings.as_ref().map(ServerSettings::auth) {
            Some(Auth::Password | Auth::Token) => Some(SecretSlot::Password(id)),
            Some(Auth::OAuth2(_)) => Some(SecretSlot::OAuthRefresh(id)),
            Some(Auth::ClientCertificate(_)) | None => None,
        };
        let needs_credentials = slot.is_some_and(|slot| {
            let kept = self.shared.secrets.get(slot).map_err(Error::from);
            let unread =
                BackupIssue::new(BackupItem::Credentials, BackupReason::SecretsUnavailable)
                    .of(&entry.address);
            note(kept, issues, unread).flatten().is_none()
        });
        if settings.is_none() {
            issues.push(
                BackupIssue::new(BackupItem::ServerSettings, BackupReason::Incomplete)
                    .of(&entry.address),
            );
        }
        Ok(needs_credentials)
    }

    /// The rules and the automatic reply of a backup, for an account that
    /// has none: what an account already has is not replaced.
    ///
    /// The rules come back all or none. Without one of them the others would
    /// see mail its `stop` kept from them, and an account that has some rules
    /// could not get the missing one from a second restore.
    fn restore_rules(
        &self,
        id: AccountId,
        address: &EmailAddress,
        rules: Option<Vec<Rule<Vec<String>>>>,
        vacation: Option<VacationBackup>,
        issues: &mut Vec<BackupIssue>,
    ) -> Result<(), Error> {
        let refused = |item| failed(item).of(address);
        let (ids, identities) = {
            let storage = self.shared.lock()?;
            (rule_folders(&*storage, id)?, storage.identities(Some(id))?)
        };
        if let Some(rules) = rules
            && !rules.is_empty()
            && let Some(current) = note(self.rules(id), issues, refused(BackupItem::Rules))
            && current.editable
            && current.rules.is_empty()
            && let Some(mapped) =
                map_rule_set(rules, |path| ids.get(&path).copied(), address, issues)
        {
            note(
                self.set_rules(id, mapped),
                issues,
                refused(BackupItem::Rules),
            );
        }
        if let Some(backup) = vacation
            && let Some(current) = note(
                self.vacation(id),
                issues,
                refused(BackupItem::AutomaticReply),
            )
            && current == Vacation::default()
        {
            match backup.resolve(&identities, &ids) {
                Ok(vacation) => {
                    note(
                        self.set_vacation(id, vacation),
                        issues,
                        refused(BackupItem::AutomaticReply),
                    );
                }
                Err(reason) => {
                    issues.push(BackupIssue::new(BackupItem::AutomaticReply, reason).of(address))
                }
            }
        }
        Ok(())
    }

    /// Adds the backup's removed addresses and removes the collected
    /// contacts holding them.
    fn restore_forgotten(&self, forgotten: &[String]) -> Result<(), Error> {
        let list: Vec<String> = forgotten
            .iter()
            .map(|address| address.trim().to_lowercase())
            .filter(|address| !address.is_empty())
            .collect();
        if list.is_empty() {
            return Ok(());
        }
        let mut storage = self.shared.lock()?;
        storage.forget_addresses(&list)?;
        let mut removed = false;
        for stored in storage.contacts(&[])? {
            if stored.contact.collected
                && stored.contact.fields.emails.iter().any(|email| {
                    list.iter()
                        .any(|address| email.address.trim().eq_ignore_ascii_case(address))
                })
            {
                storage.delete_contact(stored.contact.id)?;
                removed = true;
            }
        }
        if removed {
            storage.publish(Event::ContactsChanged);
        }
        Ok(())
    }

    /// Adds the contacts that are not here yet and leaves those that are as
    /// they are. People share addresses and names, so the same one is the
    /// saved contact with the same UID, else with the same fields; an older
    /// file has no UIDs, and there a shared name and address do. A collected
    /// contact gives way to the saved one. Returns what a group calls each
    /// contact, `None` for one that could not be restored.
    fn restore_contacts(
        &self,
        contacts: Vec<ContactBackup>,
        report: &mut RestoreReport,
    ) -> Result<Vec<Option<String>>, Error> {
        let (known, mut taken) = {
            let storage = self.shared.lock()?;
            let contacts = storage.contacts(&[])?;
            let taken: HashSet<String> = contacts
                .iter()
                .chain(&storage.contact_groups()?)
                .map(|stored| stored.contact.uid.clone())
                .collect();
            let known: Vec<Contact> = contacts
                .into_iter()
                .map(|stored| stored.contact)
                .filter(|contact| !contact.collected)
                .collect();
            (known, taken)
        };
        let mut keys = Vec::with_capacity(contacts.len());
        for ContactBackup { uid, fields } in contacts {
            let uid = uid.filter(|uid| !uid.trim().is_empty());
            let name = fields.name.clone();
            // As written, or as an earlier restore stored it.
            let held = |fields: &ContactFields| {
                known
                    .iter()
                    .find(|contact| uid.as_deref() == Some(contact.uid.as_str()))
                    .or_else(|| known.iter().find(|contact| contact.fields == *fields))
                    .or_else(|| {
                        known
                            .iter()
                            .find(|contact| uid.is_none() && same_person(&contact.fields, fields))
                    })
                    .map(|contact| member_key(&contact.uid))
            };
            if let Some(key) = held(&fields) {
                keys.push(Some(key));
                continue;
            }
            let added = normalize(fields, true).and_then(|fields| {
                if let Some(key) = held(&fields) {
                    return Ok(key);
                }
                let free = uid.clone().filter(|uid| taken.insert(uid.clone()));
                let uid = self.add_contact(fields, None, None, free)?;
                report.contacts = report.contacts.saturating_add(1);
                Ok(member_key(&uid))
            });
            match added {
                Ok(key) => keys.push(Some(key)),
                Err(error) => {
                    let issue = failed(BackupItem::Contact);
                    let issue = if name.is_empty() {
                        issue
                    } else {
                        issue.named(name)
                    };
                    leave_out(&error, &mut report.issues, issue);
                    keys.push(None);
                }
            }
        }
        Ok(keys)
    }

    /// Adds the groups, or to a group of the same name that is here the
    /// members it lacks. `members` is what [`Self::restore_contacts`]
    /// returned.
    fn restore_contact_groups(
        &self,
        groups: Vec<ContactGroupBackup>,
        members: &[Option<String>],
        issues: &mut Vec<BackupIssue>,
    ) -> Result<(), Error> {
        if groups.is_empty() {
            return Ok(());
        }
        let mut held: Vec<Contact> = self
            .shared
            .lock()?
            .contact_groups()?
            .into_iter()
            .filter(is_local)
            .map(|stored| stored.contact)
            .collect();
        for group in groups {
            let wanted = group.contacts.len();
            let mut keys: Vec<String> = group
                .contacts
                .into_iter()
                .filter_map(|place| members.get(place).cloned().flatten())
                .collect();
            if keys.len() < wanted {
                issues.push(
                    BackupIssue::new(BackupItem::ContactGroup, BackupReason::Incomplete)
                        .named(&group.name),
                );
            }
            keys.extend(group.synced);
            // Each group here stands for one of the backup: two of one name
            // stay two.
            let here = held
                .iter()
                .position(|contact| contact.fields.name == group.name)
                .map(|at| held.remove(at).id);
            note(
                self.restore_contact_group(here, &group.name, keys),
                issues,
                failed(BackupItem::ContactGroup).named(&group.name),
            );
        }
        Ok(())
    }

    fn restore_network(
        &self,
        network: NetworkBackup,
        issues: &mut Vec<BackupIssue>,
    ) -> Result<(), Error> {
        let current = self.shared.lock()?.network()?;
        if let Some(proxy) = network.proxy
            && current.proxy.is_none()
        {
            let address = format!("{}:{}", proxy.host, proxy.port);
            if let Some(proxy) = new_proxy(proxy) {
                note(
                    self.set_proxy(Some(proxy)),
                    issues,
                    failed(BackupItem::Proxy),
                );
            } else {
                issues.push(
                    BackupIssue::new(BackupItem::Proxy, BackupReason::PasswordNeeded)
                        .named(address),
                );
            }
        }
        if current.options.mode == ProxyMode::default() && network.mode != ProxyMode::default() {
            note(
                self.set_proxy_mode(network.mode),
                issues,
                failed(BackupItem::ProxyMode),
            );
        }
        if current.options.bypass.is_empty() && !network.bypass.is_empty() {
            note(
                self.set_proxy_bypass(network.bypass),
                issues,
                failed(BackupItem::ProxyBypass),
            );
        }
        if current.options.revocation == RevocationPolicy::default()
            && network.revocation != RevocationPolicy::default()
        {
            note(
                self.set_revocation_policy(network.revocation),
                issues,
                failed(BackupItem::RevocationPolicy),
            );
        }
        for pem in network.authorities {
            note(
                self.add_trusted_certificate(&pem),
                issues,
                failed(BackupItem::CertificateAuthority),
            );
        }
        for pin in network.pins {
            let pinned = match pin.kind {
                PinKind::Certificate => self.pin_certificate(&pin.host, pin.port, &pin.sha256),
                PinKind::PublicKey => self.pin_public_key(&pin.host, pin.port, &pin.sha256),
            };
            note(
                pinned,
                issues,
                failed(BackupItem::PinnedCertificate).named(format!("{}:{}", pin.host, pin.port)),
            );
        }
        Ok(())
    }

    fn restore_smime(&self, smime: SmimeBackup, issues: &mut Vec<BackupIssue>) {
        for pem in smime.authorities {
            note(
                self.add_smime_authority(&pem),
                issues,
                failed(BackupItem::SmimeAuthority),
            );
        }
        for trusted in smime.certificates {
            note(
                self.trust_smime_certificate(&trusted.fingerprint, &trusted.address),
                issues,
                failed(BackupItem::SmimeCertificate).named(&trusted.fingerprint),
            );
        }
    }

    fn restore_keys(&self, keys: Vec<OpenedKey>, report: &mut RestoreReport) -> Result<(), Error> {
        for (key, decoded) in keys {
            // A public key that is here may still lack the secret part the
            // backup has.
            let complete = self.shared.lock()?.keys()?.iter().any(|have| {
                have.fingerprint.eq_ignore_ascii_case(&key.fingerprint)
                    && (have.secret || !key.secret)
            });
            if !complete {
                if key.secret && decoded.is_none() {
                    report.issues.push(
                        BackupIssue::new(BackupItem::Key, BackupReason::PassphraseNeeded)
                            .named(key.fingerprint),
                    );
                    continue;
                }
                let account = match &key.account {
                    Some(address) => self
                        .account_with_address(address)?
                        .map(|account| account.id),
                    None => None,
                };
                if !backup_key_allowed(key.secret, key.account.is_some(), account.is_some()) {
                    report.issues.push(
                        BackupIssue::new(BackupItem::Key, BackupReason::AccountMissing)
                            .named(key.fingerprint),
                    );
                    continue;
                }
                let restored = decoded
                    .unwrap_or_else(|| Ok(self.shared.crypto.import(&key.data.0, None)?))
                    .and_then(|keys| self.restore_key(keys, account));
                let issue = failed(BackupItem::Key).named(&key.fingerprint);
                let Some(()) = note(restored, &mut report.issues, issue) else {
                    continue;
                };
                report.keys = report.keys.saturating_add(1);
            }
            if key.verified {
                note(
                    self.set_key_verified(&key.fingerprint, true),
                    &mut report.issues,
                    failed(BackupItem::KeyVerification).named(&key.fingerprint),
                );
            }
        }
        Ok(())
    }

    fn restore_new_mail(
        &self,
        settings: NewMailBackup,
        issues: &mut Vec<BackupIssue>,
    ) -> Result<(), Error> {
        // Once per account: it may have the setting for many folders.
        let mut missing = |address: &EmailAddress, reason| {
            let issue = BackupIssue::new(BackupItem::FolderNotifications, reason).of(address);
            if !issues.contains(&issue) {
                issues.push(issue);
            }
        };
        for folder in settings.folders {
            let Some(account) = self.account_with_address(&folder.account)? else {
                missing(&folder.account, BackupReason::AccountMissing);
                continue;
            };
            let (mailbox, decided) = {
                let storage = self.shared.lock()?;
                let mailbox = storage
                    .mailboxes(Some(account.id))?
                    .into_iter()
                    .find(|stored| stored.mailbox.path == folder.path)
                    .map(|stored| stored.mailbox.id);
                let decided = match mailbox {
                    Some(mailbox) => storage
                        .mailbox_notifications()?
                        .iter()
                        .any(|(id, _)| *id == mailbox),
                    None => false,
                };
                (mailbox, decided)
            };
            match mailbox {
                Some(_) if decided => {}
                Some(mailbox) => {
                    self.set_mailbox_notify(mailbox, Some(folder.notify))?;
                }
                None => missing(&folder.account, BackupReason::FolderMissing),
            }
        }
        let mut vip = self.shared.lock()?.vip_senders()?;
        let before = vip.len();
        for address in settings.vip {
            let lower = address.as_str().to_lowercase();
            if !vip.contains(&lower) {
                vip.push(lower);
            }
        }
        if vip.len() != before {
            let addresses = vip
                .into_iter()
                .filter_map(|address| EmailAddress::parse(&address).ok())
                .collect();
            self.set_vip_senders(addresses)?;
        }
        Ok(())
    }

    /// Adds the decisions this device has not made itself, and switches the
    /// screening on when it was on.
    fn restore_senders(&self, backup: SenderPolicies) -> Result<(), Error> {
        let (current, own) = {
            let storage = self.shared.lock()?;
            (storage.sender_policies()?, own_addresses(&*storage)?)
        };
        for (senders, decision) in [
            (backup.accepted, SenderDecision::Accept),
            (backup.blocked, SenderDecision::Block),
        ] {
            let new: Vec<String> = senders
                .into_iter()
                .map(|sender| sender_key(&sender))
                .filter(|sender| {
                    !sender.is_empty()
                        && !own.contains(sender)
                        && !current.accepted.contains(sender)
                        && !current.blocked.contains(sender)
                })
                .collect();
            if !new.is_empty() {
                self.decide_senders(&new, decision)?;
            }
        }
        if backup.screening && !current.screening {
            self.set_sender_screening(true)?;
        }
        Ok(())
    }

    fn account_with_address(&self, address: &EmailAddress) -> Result<Option<Account>, Error> {
        Ok(self.shared.lock()?.accounts()?.into_iter().find(|account| {
            account
                .address
                .as_str()
                .eq_ignore_ascii_case(address.as_str())
        }))
    }
}

// None is a global grant for secret keys, not a fallback for a failed lookup.
fn backup_key_allowed(secret: bool, scoped: bool, resolved: bool) -> bool {
    !secret || !scoped || resolved
}

fn backup_format_supported(found: u32) -> bool {
    found <= FORMAT
}

enum BackupIdentityAction<I> {
    Add,
    Keep,
    Update(I),
}

/// Only a newly created account can replace its generated identity.
fn backup_identity_action<I>(account_added: bool, existing: Option<I>) -> BackupIdentityAction<I> {
    match existing {
        Some(id) if account_added => BackupIdentityAction::Update(id),
        Some(_) => BackupIdentityAction::Keep,
        None => BackupIdentityAction::Add,
    }
}

// A device-local ID is never a fallback for an unresolved address or path.
fn restored_scope<T>(original: T, local: bool, resolved: Option<T>) -> Option<T> {
    if local { resolved } else { Some(original) }
}

fn folder_backup(
    storage: &dyn Storage,
    issues: &mut Vec<BackupIssue>,
) -> Result<(NewMailBackup, Vec<SavedSearchBackup>), Error> {
    let settings = notify::settings(storage)?;
    let accounts: HashMap<AccountId, EmailAddress> = storage
        .accounts()?
        .into_iter()
        .map(|account| (account.id, account.address))
        .collect();
    let places: HashMap<MailboxId, (AccountId, Vec<String>)> = storage
        .mailboxes(None)?
        .into_iter()
        .map(|stored| {
            (
                stored.mailbox.id,
                (stored.mailbox.account, stored.mailbox.path),
            )
        })
        .collect();
    let folders = settings
        .folders
        .into_iter()
        .filter_map(|folder| {
            let (account, path) = places.get(&folder.mailbox)?;
            Some(FolderNotifyBackup {
                account: accounts.get(account)?.clone(),
                path: path.clone(),
                notify: folder.notify,
            })
        })
        .collect();
    let mut searches = Vec::new();
    for saved in storage.saved_searches()? {
        let binding = match saved.search.scope {
            SearchScope::All | SearchScope::Role(_) => None,
            SearchScope::Account(id) => accounts.get(&id).map(|account| SearchBinding {
                account: account.clone(),
                path: None,
            }),
            SearchScope::Mailbox(id) => places.get(&id).and_then(|(owner, path)| {
                Some(SearchBinding {
                    account: accounts.get(owner)?.clone(),
                    path: Some(path.clone()),
                })
            }),
        };
        if binding.is_none()
            && matches!(
                saved.search.scope,
                SearchScope::Account(_) | SearchScope::Mailbox(_)
            )
        {
            issues.push(
                BackupIssue::new(BackupItem::SavedSearch, BackupReason::FolderMissing)
                    .named(saved.name),
            );
            continue;
        }
        searches.push(SavedSearchBackup {
            name: saved.name,
            search: saved.search,
            binding,
        });
    }
    Ok((
        NewMailBackup {
            folders,
            vip: settings.vip,
        },
        searches,
    ))
}

/// Settings fit to keep for an account without credentials yet: the same
/// checks a configuration makes, short of the secret.
fn check_settings(settings: &ServerSettings) -> Result<(), Error> {
    if settings.auth() == Auth::Token && !matches!(settings, ServerSettings::Jmap(_)) {
        return Err(
            AuthError::new(AuthErrorKind::Invalid, "API tokens require a JMAP account").into(),
        );
    }
    // The checks want a secret to send; whatever stands in for it is not kept.
    let stand_in = matches!(settings.auth(), Auth::Password | Auth::Token).then_some("-");
    driver::validate(settings, stand_in).map(drop)
}

/// The proxy as a command gives it, when it needs no password. SOCKS4 has a
/// user id and never a password.
fn new_proxy(proxy: Proxy) -> Option<NewProxy> {
    let login = match proxy.username {
        None => None,
        Some(username) if proxy.kind == ProxyKind::Socks4 => Some(ProxyLogin {
            username,
            password: String::new(),
        }),
        Some(_) => return None,
    };
    Some(NewProxy {
        kind: proxy.kind,
        host: proxy.host,
        port: proxy.port,
        login,
    })
}

/// The route as a command gives it, when it needs no password.
fn new_route(route: ProxyRoute) -> Option<NewProxyRoute> {
    match route {
        ProxyRoute::Direct => Some(NewProxyRoute::Direct),
        ProxyRoute::System => Some(NewProxyRoute::System),
        ProxyRoute::Proxy(proxy) => new_proxy(proxy).map(NewProxyRoute::Proxy),
    }
}

fn failed(item: BackupItem) -> BackupIssue {
    BackupIssue::new(item, BackupReason::Failed)
}

/// Adds `issue`, whose cause only the log has.
fn leave_out(error: &Error, issues: &mut Vec<BackupIssue>, issue: BackupIssue) {
    log::warn!("a backup leaves out {:?}: {error}", issue.item);
    issues.push(issue);
}

/// Keeps the success of `result`; a failure becomes `issue`.
fn note<T>(
    result: Result<T, Error>,
    issues: &mut Vec<BackupIssue>,
    issue: BackupIssue,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            leave_out(&error, issues, issue);
            None
        }
    }
}

/// Whether the contacts have the same name and share an address.
fn same_person(a: &ContactFields, b: &ContactFields) -> bool {
    a.name == b.name
        && a.emails.iter().any(|left| {
            b.emails
                .iter()
                .any(|right| left.address.eq_ignore_ascii_case(&right.address))
        })
}

/// Whether the contact or group is on this device only.
fn is_local(stored: &StoredContact) -> bool {
    stored.link.is_none() && stored.contact.source.is_none()
}

/// A certificate's DER as PEM, which the engine's readers take.
fn pem_of(der: &[u8]) -> String {
    let encoded = STANDARD.encode(der);
    let mut pem = String::with_capacity(encoded.len() + encoded.len() / 64 + 64);
    pem.push_str("-----BEGIN CERTIFICATE-----\n");
    for line in encoded.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).unwrap_or_default());
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

/// Only paths naming a single usable folder travel safely between devices.
fn rule_folders(
    storage: &dyn Storage,
    account: AccountId,
) -> Result<HashMap<Vec<String>, MailboxId>, Error> {
    let mut paths = HashMap::new();
    for stored in storage.mailboxes(Some(account))? {
        if stored.mailbox.selectable && !crate::ops::is_placeholder(&stored.remote) {
            paths
                .entry(stored.mailbox.path)
                .and_modify(|id| *id = None)
                .or_insert(Some(stored.mailbox.id));
        }
    }
    Ok(paths
        .into_iter()
        .filter_map(|(path, id)| Some((path, id?)))
        .collect())
}

/// Omitting one rule can expose the mail it protects to a later deletion
/// or forward. Export and restore the complete ordered set or none of it.
fn map_rule_set<F, G>(
    rules: Vec<Rule<F>>,
    mut folder: impl FnMut(F) -> Option<G>,
    address: &EmailAddress,
    issues: &mut Vec<BackupIssue>,
) -> Option<Vec<Rule<G>>> {
    let count = rules.len();
    let mut mapped = Vec::with_capacity(count);
    for rule in rules {
        let name = rule.name.clone();
        match map_rule(rule, &mut folder) {
            Some(rule) => mapped.push(rule),
            None => issues.push(
                BackupIssue::new(BackupItem::Rules, BackupReason::FolderMissing)
                    .of(address)
                    .named(name),
            ),
        }
    }
    (mapped.len() == count).then_some(mapped)
}

/// The rule with its folders turned into `G`; `None` when one has no
/// counterpart.
fn map_rule<F, G>(rule: Rule<F>, folder: &mut impl FnMut(F) -> Option<G>) -> Option<Rule<G>> {
    let mut actions = Vec::with_capacity(rule.actions.len());
    for action in rule.actions {
        actions.push(map_action(action, folder)?);
    }
    Some(Rule {
        id: None,
        name: rule.name,
        enabled: rule.enabled,
        all: rule.all,
        conditions: rule.conditions,
        actions,
        stop: rule.stop,
    })
}

fn map_action<F, G>(
    action: RuleAction<F>,
    folder: &mut impl FnMut(F) -> Option<G>,
) -> Option<RuleAction<G>> {
    Some(match action {
        RuleAction::MoveTo(target) => RuleAction::MoveTo(folder(target)?),
        RuleAction::CopyTo(target) => RuleAction::CopyTo(folder(target)?),
        RuleAction::MarkRead => RuleAction::MarkRead,
        RuleAction::Flag => RuleAction::Flag,
        RuleAction::AddKeyword(keyword) => RuleAction::AddKeyword(keyword),
        RuleAction::Delete => RuleAction::Delete,
        RuleAction::Forward(address) => RuleAction::Forward(address),
        RuleAction::Reject(reason) => RuleAction::Reject(reason),
        RuleAction::Ereject(reason) => RuleAction::Ereject(reason),
        RuleAction::Discard => RuleAction::Discard,
        RuleAction::AddHeader { name, value, last } => RuleAction::AddHeader { name, value, last },
        RuleAction::DeleteHeader { name, value } => RuleAction::DeleteHeader { name, value },
        RuleAction::Notify { to, message } => RuleAction::Notify { to, message },
        RuleAction::Redirect(address) => RuleAction::Redirect(address),
        RuleAction::ForwardAsAttachment(address) => RuleAction::ForwardAsAttachment(address),
    })
}
