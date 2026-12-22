//! OpenPGP keys and S/MIME certificates: reading them, changing them,
//! publishing them and finding a correspondent's. Passphrases and secret
//! keys only pass through; nothing here keeps, logs or reports one.

use std::rc::Rc;

use fluxmail_proto::{
    AccountId, AutocryptPreference, Bytes, Command, DiscoveredCertificate, DiscoveredKey,
    EmailAddress, Event, KeyGeneration, KeyId, KeyImport, KeyInfo, KeyPublication,
    KeyPublishTarget, KeyRevocationReason, Keyserver, MessageId, MessageSummary, Query, Response,
    Search, SearchCriteria, SearchScope, SecretKeyExport,
};

use super::{Message, Store, security::Feed};

/// The subject every client gives a Setup Message (Autocrypt Level 1,
/// section 4.4), which finds the ones already in the mailbox.
const SETUP_SUBJECT: &str = "Autocrypt Setup Message";

fn shared(keys: Vec<KeyInfo>) -> Vec<Rc<KeyInfo>> {
    keys.into_iter().map(Rc::new).collect()
}

fn unexpected<T>() -> Result<T, Message> {
    Err(Message::Internal(
        "the engine answered with another response".to_owned(),
    ))
}

impl Store {
    pub(crate) fn watch_keys(self) -> Feed<Vec<Rc<KeyInfo>>> {
        Feed::watch(
            self,
            || Query::Keys,
            |response| match response {
                Response::Keys(keys) => Some(shared(keys)),
                _ => None,
            },
            |event| match event {
                Event::KeysChanged(keys) => Some(shared(keys.clone())),
                _ => None,
            },
        )
    }

    pub(crate) fn watch_keyservers(self) -> Feed<Vec<Keyserver>> {
        Feed::watch(
            self,
            || Query::Keyservers,
            |response| match response {
                Response::Keyservers(servers) => Some(servers),
                _ => None,
            },
            |event| match event {
                Event::KeyserversChanged(servers) => Some(servers.clone()),
                _ => None,
            },
        )
    }

    pub(crate) fn watch_key_publications(self) -> Feed<Vec<KeyPublication>> {
        Feed::watch(
            self,
            || Query::KeyPublications,
            |response| match response {
                Response::KeyPublications(publications) => Some(publications),
                _ => None,
            },
            |event| match event {
                Event::KeyPublicationsChanged(publications) => Some(publications.clone()),
                _ => None,
            },
        )
    }

    pub(crate) async fn generate_key(
        self,
        account: AccountId,
        options: KeyGeneration,
    ) -> Result<(), Message> {
        self.send(Command::GenerateKey { account, options }).await
    }

    pub(crate) async fn import_key(
        self,
        account: Option<AccountId>,
        data: Vec<u8>,
        passphrase: Option<String>,
    ) -> Result<(), Message> {
        self.send(Command::ImportKey(KeyImport {
            account,
            data: Bytes(data),
            passphrase,
        }))
        .await
    }

    pub(crate) async fn remove_key(self, id: KeyId) -> Result<(), Message> {
        self.send(Command::RemoveKey { id }).await
    }

    /// The pages offer this only for a protected key of the person's own,
    /// whose one invalid input left is the passphrase.
    pub(crate) async fn unlock_key(self, id: KeyId, passphrase: String) -> Result<(), Message> {
        self.send(Command::UnlockKey { id, passphrase })
            .await
            .map_err(|message| match message {
                Message::Invalid(_) => Message::Label("security.key.wrong_passphrase"),
                message => message,
            })
    }

    /// Opens a protected key when the person gave its passphrase; without
    /// one the key may be unlocked already, and the engine refuses if not.
    pub(crate) async fn unlock_for(
        self,
        id: KeyId,
        passphrase: Option<String>,
    ) -> Result<(), Message> {
        match passphrase {
            Some(passphrase) => self.unlock_key(id, passphrase).await,
            None => Ok(()),
        }
    }

    pub(crate) async fn lock_key(self, id: KeyId) -> Result<(), Message> {
        self.send(Command::LockKey { id }).await
    }

    pub(crate) async fn change_key_passphrase(
        self,
        id: KeyId,
        current: Option<String>,
        new: Option<String>,
    ) -> Result<(), Message> {
        self.send(Command::ChangeKeyPassphrase { id, current, new })
            .await
    }

    pub(crate) async fn set_key_expiry(
        self,
        id: KeyId,
        expires_in_days: Option<u32>,
    ) -> Result<(), Message> {
        self.send(Command::SetKeyExpiry {
            id,
            expires_in_days,
        })
        .await
    }

    pub(crate) async fn revoke_key(
        self,
        id: KeyId,
        reason: KeyRevocationReason,
        description: String,
    ) -> Result<(), Message> {
        self.send(Command::RevokeKey {
            id,
            reason,
            description,
        })
        .await
    }

    pub(crate) async fn set_key_verified(
        self,
        fingerprint: String,
        verified: bool,
    ) -> Result<(), Message> {
        self.send(Command::SetKeyVerified {
            fingerprint,
            verified,
        })
        .await
    }

    pub(crate) async fn publish_key(
        self,
        key: KeyId,
        target: KeyPublishTarget,
    ) -> Result<(), Message> {
        self.send(Command::PublishKey { key, target }).await
    }

    pub(crate) async fn export_key(self, id: KeyId) -> Result<String, Message> {
        match self.request(Query::ExportKey { id }).await? {
            Response::ExportKey(text) => Ok(text),
            _ => unexpected(),
        }
    }

    pub(crate) async fn export_secret_key(
        self,
        id: KeyId,
        passphrase: String,
    ) -> Result<SecretKeyExport, Message> {
        match self
            .request(Query::ExportSecretKey { id, passphrase })
            .await?
        {
            Response::ExportSecretKey(export) => Ok(export),
            _ => unexpected(),
        }
    }

    pub(crate) async fn certificate_request(self, id: KeyId) -> Result<String, Message> {
        match self.request(Query::CertificateRequest { id }).await? {
            Response::CertificateRequest(text) => Ok(text),
            _ => unexpected(),
        }
    }

    pub(crate) async fn revocation_certificate(self, id: KeyId) -> Result<String, Message> {
        match self.request(Query::RevocationCertificate { id }).await? {
            Response::RevocationCertificate(text) => Ok(text),
            _ => unexpected(),
        }
    }

    async fn keyservers(self) -> Result<Vec<Keyserver>, Message> {
        match self.request(Query::Keyservers).await? {
            Response::Keyservers(servers) => Ok(servers),
            _ => unexpected(),
        }
    }

    /// The command replaces the whole list, so each change starts from the
    /// engine's current one.
    pub(crate) async fn add_keyserver(self, server: Keyserver) -> Result<(), Message> {
        let mut servers = self.keyservers().await?;
        servers.push(server);
        self.send(Command::SetKeyservers { servers }).await
    }

    pub(crate) async fn remove_keyserver(self, url: String) -> Result<(), Message> {
        let mut servers = self.keyservers().await?;
        servers.retain(|server| server.url != url);
        self.send(Command::SetKeyservers { servers }).await
    }

    pub(crate) async fn discover_keys(
        self,
        address: EmailAddress,
    ) -> Result<Vec<DiscoveredKey>, Message> {
        match self.request(Query::DiscoverKeys { address }).await? {
            Response::DiscoveredKeys(keys) => Ok(keys),
            _ => unexpected(),
        }
    }

    pub(crate) async fn import_discovered_key(
        self,
        address: EmailAddress,
        fingerprint: String,
    ) -> Result<(), Message> {
        self.send(Command::ImportDiscoveredKey {
            address,
            fingerprint,
        })
        .await
    }

    /// The S/MIME certificates the directories hold for `address`. Nothing is
    /// kept.
    pub(crate) async fn discover_certificates(
        self,
        address: String,
    ) -> Result<Vec<DiscoveredCertificate>, Message> {
        match self
            .request(Query::DiscoverCertificates { address })
            .await?
        {
            Response::DiscoveredCertificates(certificates) => Ok(certificates),
            _ => unexpected(),
        }
    }

    /// Keeps the one of [`Self::discover_certificates`] with `fingerprint`.
    pub(crate) async fn import_discovered_certificate(
        self,
        address: String,
        fingerprint: String,
    ) -> Result<(), Message> {
        self.send(Command::ImportDiscoveredCertificate {
            address,
            fingerprint,
        })
        .await
    }

    pub(crate) async fn autocrypt_preference(
        self,
        account: AccountId,
    ) -> Result<AutocryptPreference, Message> {
        match self.request(Query::AutocryptPreference { account }).await? {
            Response::AutocryptPreference(preference) => Ok(preference),
            _ => unexpected(),
        }
    }

    /// No event announces this preference: the answer is what the engine
    /// holds after the change.
    pub(crate) async fn set_autocrypt_preference(
        self,
        account: AccountId,
        preference: AutocryptPreference,
    ) -> Result<AutocryptPreference, Message> {
        self.send(Command::SetAutocryptPreference {
            account,
            preference,
        })
        .await?;
        self.autocrypt_preference(account).await
    }

    pub(crate) async fn autocrypt_setup_code(self) -> Result<String, Message> {
        match self.request(Query::AutocryptSetupCode).await? {
            Response::AutocryptSetupCode(code) => Ok(code),
            _ => unexpected(),
        }
    }

    pub(crate) async fn send_autocrypt_setup(
        self,
        account: AccountId,
        setup_code: String,
    ) -> Result<(), Message> {
        self.send(Command::SendAutocryptSetupMessage {
            account,
            setup_code,
        })
        .await
    }

    /// The Setup Messages stored for an account, newest first.
    pub(crate) async fn autocrypt_setup_messages(
        self,
        account: AccountId,
    ) -> Result<Vec<MessageSummary>, Message> {
        let result = self
            .search_page(Search {
                scope: SearchScope::Account(account),
                criteria: SearchCriteria {
                    subject: Some(SETUP_SUBJECT.to_owned()),
                    ..SearchCriteria::default()
                },
                remote: false,
                limit: 10,
                cursor: None,
            })
            .await?;
        Ok(result.messages)
    }

    pub(crate) async fn import_autocrypt_setup(
        self,
        message: MessageId,
        setup_code: String,
    ) -> Result<(), Message> {
        self.send(Command::ImportAutocryptSetupMessage {
            message,
            setup_code,
        })
        .await
        .map_err(|message| match message {
            Message::Invalid(_) => Message::Label("security.transfer.wrong_code"),
            message => message,
        })
    }
}
