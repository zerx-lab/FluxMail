//! The settings backup: one JSON file with a format version that holds what
//! a person set up, and its restore.
//!
//! What is in it: every account with its server settings, name, identities,
//! rules and automatic reply, junk filter switch and proxy route; the global
//! proxy and network options, trusted authorities and pins; the S/MIME trust;
//! local contacts and the addresses removed from the collected ones; saved
//! searches; public keys and certificates with their verification; and which
//! folders announce new mail.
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

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_proto::{
    Account, AccountId, Auth, BackupExport, Bytes, CertificatePin, ContactFields, EmailAddress,
    Event, IdentityFields, KeyImport, KeywordHue, MailboxId, NewAccount, NewProxy, NewProxyRoute,
    PinKind, Proxy, ProxyMode, ProxyRoute, RestoreReport, RestoredAccount, RestoredAccountOutcome,
    RevocationPolicy, Rule, RuleAction, Search, SearchScope, ServerSettings, TagId,
    TrustedCertificate, Vacation,
};
use serde::{Deserialize, Serialize};

use super::{Engine, notify};
use crate::{AuthError, AuthErrorKind, Error, SecretSlot, Storage, StorageError, driver};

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
    contacts: Vec<ContactFields>,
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

impl Engine {
    pub(super) fn export_backup(
        &self,
        secret_key_passphrase: Option<&str>,
    ) -> Result<BackupExport, Error> {
        let mut warnings = Vec::new();
        let accounts = self.shared.lock()?.accounts()?;
        let mut backup = Backup {
            format: FORMAT,
            accounts: Vec::with_capacity(accounts.len()),
            contacts: Vec::new(),
            forgotten: Vec::new(),
            tags: Vec::new(),
            saved_searches: Vec::new(),
            network: NetworkBackup::default(),
            smime: SmimeBackup::default(),
            keys: Vec::new(),
            new_mail: NewMailBackup::default(),
        };
        for account in &accounts {
            backup
                .accounts
                .push(self.backup_account(account, &mut warnings)?);
        }
        {
            let storage = self.shared.lock()?;
            backup.contacts = storage
                .contacts(&[])?
                .into_iter()
                .filter(|stored| {
                    stored.link.is_none()
                        && stored.contact.source.is_none()
                        && !stored.contact.collected
                })
                .map(|stored| stored.contact.fields)
                .collect();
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
            (backup.new_mail, backup.saved_searches) = folder_backup(&*storage, &mut warnings)?;
        }
        backup.keys = self.backup_keys(&accounts, secret_key_passphrase, &mut warnings)?;
        let data = serde_json::to_vec_pretty(&backup)
            .map_err(|error| Error::InvalidBackup(error.to_string()))?;
        Ok(BackupExport {
            data: Bytes(data),
            warnings,
        })
    }

    fn backup_account(
        &self,
        account: &Account,
        warnings: &mut Vec<String>,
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
            let paths: HashMap<MailboxId, Vec<String>> = storage
                .mailboxes(Some(id))?
                .into_iter()
                .map(|stored| (stored.mailbox.id, stored.mailbox.path))
                .collect();
            (local, all, junk_filter, proxy, paths)
        };
        let mut rules = None;
        let mut vacation = None;
        if account.settings.is_some() {
            match self.rules(id) {
                Ok(set) if set.editable => {
                    let mut kept = Vec::with_capacity(set.rules.len());
                    for rule in set.rules {
                        let name = rule.name.clone();
                        match map_rule(rule, &mut |folder| paths.get(&folder).cloned()) {
                            Some(mut rule) => {
                                rule.id = None;
                                kept.push(rule);
                            }
                            None => warnings.push(format!(
                                "{}: the rule \"{name}\" files mail in a folder that is not known and is left out",
                                account.address
                            )),
                        }
                    }
                    rules = Some(kept);
                }
                Ok(set) if set.rules.is_empty() => {}
                Ok(_) => warnings.push(format!(
                    "{}: its rules are kept by the server in a form the engine cannot edit and are not in the backup",
                    account.address
                )),
                Err(error) => warnings.push(format!(
                    "{}: its rules could not be read: {error}",
                    account.address
                )),
            }
            match self.vacation(id) {
                Ok(reply) if reply != Vacation::default() => {
                    let identity = reply.identity.and_then(|wanted| {
                        all_identities
                            .iter()
                            .find(|identity| identity.id == wanted)
                            .map(|identity| identity.address.clone())
                    });
                    let fcc = reply.fcc.and_then(|folder| paths.get(&folder).cloned());
                    vacation = Some(VacationBackup {
                        vacation: Vacation {
                            identity: None,
                            fcc: None,
                            ..reply
                        },
                        identity,
                        fcc,
                    });
                }
                Ok(_) => {}
                Err(error) => warnings.push(format!(
                    "{}: its automatic reply could not be read: {error}",
                    account.address
                )),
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
        warnings: &mut Vec<String>,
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
                warnings.push(format!(
                    "only the public key {} is backed up because its account is missing",
                    key.fingerprint
                ));
            } else if key.secret
                && let Some(passphrase) = passphrase
            {
                match self.export_secret_key(key.id, passphrase) {
                    Ok(export) => secret = Some(export.data),
                    Err(error) => warnings.push(format!(
                        "the secret key {} is not in the backup: {error}",
                        key.fingerprint
                    )),
                }
            }
            let (data, is_secret) = match secret {
                Some(data) => (data, true),
                None => match self.export_key(key.id) {
                    Ok(text) => (Bytes(text.into_bytes()), false),
                    Err(error) => {
                        warnings.push(format!(
                            "the key {} is not in the backup: {error}",
                            key.fingerprint
                        ));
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
        data: &[u8],
        secret_key_passphrase: Option<&str>,
    ) -> Result<(), Error> {
        let version: Version = serde_json::from_slice(data)
            .map_err(|error| Error::InvalidBackup(error.to_string()))?;
        if !backup_format_supported(version.format) {
            return Err(Error::BackupTooNew {
                found: version.format,
                supported: FORMAT,
            });
        }
        let backup: Backup = serde_json::from_slice(data)
            .map_err(|error| Error::InvalidBackup(error.to_string()))?;
        let mut report = RestoreReport::default();
        // Before the accounts, whose workers start collecting at once.
        self.restore_forgotten(&backup.forgotten)?;
        for entry in backup.accounts {
            let restored = self.restore_account(entry, &mut report.warnings)?;
            report.accounts.push(restored);
        }
        self.restore_contacts(backup.contacts, &mut report)?;
        let restored_tags = self.restore_tags(backup.tags, &mut report.warnings)?;
        for mut saved in backup.saved_searches {
            if let Some(tag) = saved.search.criteria.tag {
                match restored_tags.get(&tag) {
                    Some(mapped) => saved.search.criteria.tag = Some(*mapped),
                    None => {
                        report.warnings.push(format!(
                            "saved search {:?} uses a tag missing from the backup and was skipped",
                            saved.name
                        ));
                        continue;
                    }
                }
            }
            let scope = saved.search.scope;
            let local = matches!(scope, SearchScope::Account(_) | SearchScope::Mailbox(_));
            let resolved = match saved.binding {
                Some(binding) if local => self.resolve_search_binding(scope, binding)?,
                _ => None,
            };
            let Some(scope) = restored_scope(scope, local, resolved) else {
                report.warnings.push(format!(
                    "saved search {:?} needs its original account or folder and was skipped",
                    saved.name
                ));
                continue;
            };
            saved.search.scope = scope;
            // A name already taken is kept as it is.
            if self.add_saved_search(&saved.name, saved.search).is_ok() {
                report.saved_searches = report.saved_searches.saturating_add(1);
            }
        }
        self.restore_network(backup.network, &mut report.warnings)?;
        self.restore_smime(backup.smime, &mut report.warnings);
        self.restore_keys(backup.keys, secret_key_passphrase, &mut report)?;
        self.restore_new_mail(backup.new_mail, &mut report.warnings)?;
        self.shared.lock()?.publish(Event::BackupRestored(report));
        Ok(())
    }

    /// Restores the tag registry, reusing a tag that already exists by name,
    /// and returns the backup's tag ids mapped to the ids here.
    fn restore_tags(
        &self,
        tags: Vec<TagBackup>,
        warnings: &mut Vec<String>,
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
                        warnings.push(format!(
                            "tag {:?} could not be restored and was skipped",
                            tag.name
                        ));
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

    fn resolve_search_binding(
        &self,
        scope: SearchScope,
        binding: SearchBinding,
    ) -> Result<Option<SearchScope>, Error> {
        let Some(account) = self.account_with_address(&binding.account)? else {
            return Ok(None);
        };
        Ok(match (scope, binding.path) {
            (SearchScope::Account(_), None) => Some(SearchScope::Account(account.id)),
            (SearchScope::Mailbox(_), Some(path)) => self
                .shared
                .lock()?
                .mailboxes(Some(account.id))?
                .into_iter()
                .find(|stored| stored.mailbox.path == path)
                .map(|stored| SearchScope::Mailbox(stored.mailbox.id)),
            _ => None,
        })
    }

    fn restore_account(
        &self,
        entry: AccountBackup,
        warnings: &mut Vec<String>,
    ) -> Result<RestoredAccount, Error> {
        let mut notes = Vec::new();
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
        let id = account.id;
        let mut settings = account.settings;
        if settings.is_none()
            && let Some(wanted) = entry.settings
        {
            let stored = check_settings(&wanted)
                .and_then(|()| self.store_settings(id, &wanted))
                .and_then(|stored| {
                    if stored {
                        Ok(())
                    } else {
                        Err(Error::AccountNotFound(id))
                    }
                });
            if note(stored, &mut notes, "server settings").is_some() {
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
                note(done, &mut notes, "an identity");
            }
        }
        if settings.is_some() {
            self.restore_rules(id, entry.rules, entry.vacation, &mut notes)?;
        }
        if entry.junk_filter {
            note(
                self.set_junk_filter(id, true),
                &mut notes,
                "the junk filter",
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
                            &mut notes,
                            "the proxy route",
                        );
                    }
                    None => notes.push(
                        "its proxy asks for a login; set the proxy again to give the password"
                            .to_owned(),
                    ),
                }
            }
        }
        let needs_credentials = match settings.as_ref().map(ServerSettings::auth) {
            Some(Auth::Password | Auth::Token) => {
                self.shared.secrets.get(SecretSlot::Password(id))?.is_none()
            }
            Some(Auth::OAuth2(_)) => self
                .shared
                .secrets
                .get(SecretSlot::OAuthRefresh(id))?
                .is_none(),
            Some(Auth::ClientCertificate(_)) | None => false,
        };
        if settings.is_none() {
            warnings.push(format!(
                "{} has no server settings in the backup or here",
                entry.address
            ));
        }
        Ok(RestoredAccount {
            address: entry.address,
            outcome,
            needs_credentials,
            notes,
        })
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
        rules: Option<Vec<Rule<Vec<String>>>>,
        vacation: Option<VacationBackup>,
        notes: &mut Vec<String>,
    ) -> Result<(), Error> {
        let (ids, addresses) = {
            let storage = self.shared.lock()?;
            let ids: HashMap<Vec<String>, MailboxId> = storage
                .mailboxes(Some(id))?
                .into_iter()
                .map(|stored| (stored.mailbox.path, stored.mailbox.id))
                .collect();
            let addresses: Vec<_> = storage
                .identities(Some(id))?
                .into_iter()
                .map(|identity| (identity.address, identity.id))
                .collect();
            (ids, addresses)
        };
        if let Some(rules) = rules
            && !rules.is_empty()
            && let Some(current) = note(self.rules(id), notes, "the rules")
            && current.editable
            && current.rules.is_empty()
        {
            let mut mapped = Vec::with_capacity(rules.len());
            let mut unplaced = Vec::new();
            for rule in rules {
                let name = rule.name.clone();
                match map_rule(rule, &mut |path| ids.get(&path).copied()) {
                    Some(rule) => mapped.push(rule),
                    None => unplaced.push(format!("\"{name}\"")),
                }
            }
            if unplaced.is_empty() {
                note(self.set_rules(id, mapped), notes, "the rules");
            } else {
                notes.push(format!(
                    "the rules were not restored, because this device does not have the folders yet that these file mail in: {}; restore the backup again once the account has synced",
                    unplaced.join(", ")
                ));
            }
        }
        if let Some(backup) = vacation
            && let Some(current) = note(self.vacation(id), notes, "the automatic reply")
            && current == Vacation::default()
        {
            let identity = backup.identity.and_then(|wanted| {
                addresses
                    .iter()
                    .find(|(address, _)| address == &wanted)
                    .map(|(_, identity)| *identity)
            });
            let fcc = backup.fcc.and_then(|path| ids.get(&path).copied());
            note(
                self.set_vacation(
                    id,
                    Vacation {
                        identity,
                        fcc,
                        ..backup.vacation
                    },
                ),
                notes,
                "the automatic reply",
            );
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

    fn restore_contacts(
        &self,
        contacts: Vec<ContactFields>,
        report: &mut RestoreReport,
    ) -> Result<(), Error> {
        let mut known: Vec<ContactFields> = self
            .shared
            .lock()?
            .contacts(&[])?
            .into_iter()
            .map(|stored| stored.contact.fields)
            .collect();
        for fields in contacts {
            if known.iter().any(|have| same_contact(have, &fields)) {
                continue;
            }
            match self.add_contact(fields.clone(), None) {
                Ok(()) => {
                    report.contacts = report.contacts.saturating_add(1);
                    known.push(fields);
                }
                Err(error) => report
                    .warnings
                    .push(format!("a contact was not restored: {error}")),
            }
        }
        Ok(())
    }

    fn restore_network(
        &self,
        network: NetworkBackup,
        warnings: &mut Vec<String>,
    ) -> Result<(), Error> {
        let current = self.shared.lock()?.network()?;
        if let Some(proxy) = network.proxy
            && current.proxy.is_none()
        {
            if proxy.username.is_some() {
                warnings.push(format!(
                    "the proxy {}:{} asks for a login and is not restored; set it again to give the password",
                    proxy.host, proxy.port
                ));
            } else {
                let proxy = NewProxy {
                    kind: proxy.kind,
                    host: proxy.host,
                    port: proxy.port,
                    login: None,
                };
                note(self.set_proxy(Some(proxy)), warnings, "the proxy");
            }
        }
        if current.options.mode == ProxyMode::default() && network.mode != ProxyMode::default() {
            note(
                self.set_proxy_mode(network.mode),
                warnings,
                "the proxy mode",
            );
        }
        if current.options.bypass.is_empty() && !network.bypass.is_empty() {
            note(
                self.set_proxy_bypass(network.bypass),
                warnings,
                "the proxy bypass list",
            );
        }
        if current.options.revocation == RevocationPolicy::default()
            && network.revocation != RevocationPolicy::default()
        {
            note(
                self.set_revocation_policy(network.revocation),
                warnings,
                "the revocation policy",
            );
        }
        for pem in network.authorities {
            note(
                self.add_trusted_certificate(&pem),
                warnings,
                "a trusted certificate authority",
            );
        }
        for pin in network.pins {
            let pinned = match pin.kind {
                PinKind::Certificate => self.pin_certificate(&pin.host, pin.port, &pin.sha256),
                PinKind::PublicKey => self.pin_public_key(&pin.host, pin.port, &pin.sha256),
            };
            note(pinned, warnings, "a pinned certificate");
        }
        Ok(())
    }

    fn restore_smime(&self, smime: SmimeBackup, warnings: &mut Vec<String>) {
        for pem in smime.authorities {
            note(
                self.add_smime_authority(&pem),
                warnings,
                "an S/MIME authority",
            );
        }
        for trusted in smime.certificates {
            note(
                self.trust_smime_certificate(&trusted.fingerprint, &trusted.address),
                warnings,
                "a trusted S/MIME certificate",
            );
        }
    }

    fn restore_keys(
        &self,
        keys: Vec<KeyBackup>,
        passphrase: Option<&str>,
        report: &mut RestoreReport,
    ) -> Result<(), Error> {
        for key in keys {
            // A public key that is here may still lack the secret part the
            // backup has.
            let complete = self.shared.lock()?.keys()?.iter().any(|have| {
                have.fingerprint.eq_ignore_ascii_case(&key.fingerprint)
                    && (have.secret || !key.secret)
            });
            if !complete {
                if key.secret && passphrase.is_none() {
                    report.warnings.push(format!(
                        "the secret key {} needs the passphrase of the backup and is not restored",
                        key.fingerprint
                    ));
                    continue;
                }
                let account = match &key.account {
                    Some(address) => self
                        .account_with_address(address)?
                        .map(|account| account.id),
                    None => None,
                };
                if !backup_key_allowed(key.secret, key.account.is_some(), account.is_some()) {
                    report.warnings.push(format!(
                        "the secret key {} is not restored because its account is missing",
                        key.fingerprint
                    ));
                    continue;
                }
                let restored = self.restore_key(KeyImport {
                    account,
                    data: key.data,
                    passphrase: if key.secret {
                        passphrase.map(str::to_owned)
                    } else {
                        None
                    },
                });
                let Some(()) = note(restored, &mut report.warnings, "a key") else {
                    continue;
                };
                report.keys = report.keys.saturating_add(1);
            }
            if key.verified {
                note(
                    self.set_key_verified(&key.fingerprint, true),
                    &mut report.warnings,
                    "a key's verification",
                );
            }
        }
        Ok(())
    }

    fn restore_new_mail(
        &self,
        settings: NewMailBackup,
        warnings: &mut Vec<String>,
    ) -> Result<(), Error> {
        let mut missing = 0usize;
        for folder in settings.folders {
            let Some(account) = self.account_with_address(&folder.account)? else {
                missing += 1;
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
                None => missing += 1,
            }
        }
        if missing > 0 {
            warnings.push(format!(
                "{missing} new mail setting(s) name a folder this device does not have yet and are not restored"
            ));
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
    warnings: &mut Vec<String>,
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
            warnings.push(format!(
                "saved search {:?} has no account or folder and was skipped",
                saved.name
            ));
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

/// The route as a command gives it, when it needs no password.
fn new_route(route: ProxyRoute) -> Option<NewProxyRoute> {
    match route {
        ProxyRoute::Direct => Some(NewProxyRoute::Direct),
        ProxyRoute::System => Some(NewProxyRoute::System),
        ProxyRoute::Proxy(proxy) if proxy.username.is_none() => {
            Some(NewProxyRoute::Proxy(NewProxy {
                kind: proxy.kind,
                host: proxy.host,
                port: proxy.port,
                login: None,
            }))
        }
        ProxyRoute::Proxy(_) => None,
    }
}

/// Keeps the success of `result`; a failure becomes a line of `notes`.
fn note<T>(result: Result<T, Error>, notes: &mut Vec<String>, what: &str) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            notes.push(format!("{what} was not restored: {error}"));
            None
        }
    }
}

/// Whether the contacts name the same person: a shared address, or for
/// contacts without any the same name.
fn same_contact(a: &ContactFields, b: &ContactFields) -> bool {
    if a.emails.is_empty() || b.emails.is_empty() {
        return a.emails.is_empty() && b.emails.is_empty() && a.name == b.name;
    }
    a.emails.iter().any(|left| {
        b.emails
            .iter()
            .any(|right| left.address.eq_ignore_ascii_case(&right.address))
    })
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

/// The rule with its folders turned into `G`; `None` when one has no
/// counterpart.
fn map_rule<F, G>(rule: Rule<F>, folder: &mut impl FnMut(F) -> Option<G>) -> Option<Rule<G>> {
    let mut actions = Vec::with_capacity(rule.actions.len());
    for action in rule.actions {
        actions.push(map_action(action, folder)?);
    }
    Some(Rule {
        id: rule.id,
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
