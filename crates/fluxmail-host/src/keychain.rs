//! The device's credential store as the engine's [`Secrets`]: account
//! passwords, OAuth refresh tokens and private keys live in the system
//! keychain, never in the database.
//!
//! Each platform has one store: the Keychain on macOS, the protected-data
//! keychain on iOS, Credential Manager on Windows, the Secret Service
//! (GNOME Keyring, KWallet) on Linux and the Keystore-wrapped preferences on
//! Android. A platform without one fails every call rather than keeping
//! passwords somewhere unprotected.

use std::sync::{Arc, Mutex, PoisonError};

use fluxmail_engine::{SecretSlot, Secrets, SecretsError};
use keyring_core::{CredentialStore, Entry, Error};

/// Opens the platform's credential store.
type OpenStore = fn() -> keyring_core::Result<Arc<CredentialStore>>;

/// The system keychain, opened on first use: connecting to it may start a
/// daemon or fail, and an app with no configured account never needs it.
pub struct Keychain {
    /// The service name every secret is filed under; the user names the slot
    /// (see [`user`]). Two programs with their own databases number their
    /// accounts alike, so each has its own.
    service: &'static str,
    open: OpenStore,
    store: Mutex<Option<Arc<CredentialStore>>>,
}

impl Keychain {
    /// The platform's own store, holding the secrets of `service`.
    pub fn system(service: &'static str) -> Self {
        Self::new(service, open_system_store)
    }

    /// An in-memory store for integration tests, keeping them off the
    /// machine's system keychain.
    pub fn memory() -> Self {
        Self::new("FluxMail", open_memory_store)
    }

    fn new(service: &'static str, open: OpenStore) -> Self {
        Self {
            service,
            open,
            store: Mutex::new(None),
        }
    }

    /// The store, opened by the first call that finds it closed. A failed
    /// open is not remembered: the keychain may be reachable next time.
    fn store(&self) -> Result<Arc<CredentialStore>, SecretsError> {
        let mut slot = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(store) = slot.as_ref() {
            return Ok(Arc::clone(store));
        }
        let store = (self.open)().map_err(SecretsError::new)?;
        *slot = Some(Arc::clone(&store));
        Ok(store)
    }

    fn entry(&self, slot: SecretSlot) -> Result<Entry, SecretsError> {
        Entry::new_in_store(&self.store()?, self.service, &user(slot)).map_err(SecretsError::new)
    }
}

/// The keychain user a slot is filed under. A password keeps the bare
/// account id, as before slots existed, so saved passwords survive.
fn user(slot: SecretSlot) -> String {
    match slot {
        SecretSlot::Password(account) => account.to_string(),
        SecretSlot::OAuthRefresh(account) => format!("oauth-{account}"),
        SecretSlot::PrivateKey(key) => format!("key-{key}"),
        SecretSlot::DkimKey(identity) => format!("dkim-{identity}"),
        SecretSlot::ProxyPassword => "proxy".to_owned(),
        SecretSlot::AccountProxyPassword(account) => format!("proxy-{account}"),
        SecretSlot::DirectoryPassword(directory) => format!("directory-{directory}"),
        SecretSlot::CardDavPassword(account) => format!("carddav-{account}"),
        SecretSlot::OAuthClient(account) => format!("oauth-client-{account}"),
    }
}

impl Secrets for Keychain {
    fn get(&self, slot: SecretSlot) -> Result<Option<String>, SecretsError> {
        match self.entry(slot)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(Error::NoEntry) => Ok(None),
            Err(error) => Err(SecretsError::new(error)),
        }
    }

    fn set(&self, slot: SecretSlot, value: &str) -> Result<(), SecretsError> {
        self.entry(slot)?
            .set_password(value)
            .map_err(SecretsError::new)
    }

    fn delete(&self, slot: SecretSlot) -> Result<(), SecretsError> {
        match self.entry(slot)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(SecretsError::new(error)),
        }
    }
}

fn open_memory_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(keyring_core::mock::Store::new()?)
}

#[cfg(target_os = "macos")]
fn open_system_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(apple_native_keyring_store::keychain::Store::new()?)
}

#[cfg(target_os = "ios")]
fn open_system_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(apple_native_keyring_store::protected::Store::new()?)
}

#[cfg(target_os = "windows")]
fn open_system_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(windows_native_keyring_store::Store::new()?)
}

#[cfg(target_os = "linux")]
fn open_system_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(zbus_secret_service_keyring_store::Store::new()?)
}

/// NSH sets up `ndk-context` before the app's code runs, which is what the
/// store reads the application context from.
#[cfg(target_os = "android")]
fn open_system_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(android_native_keyring_store::Store::new()?)
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "linux",
    target_os = "android"
)))]
fn open_system_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Err(Error::NotSupportedByStore(
        "this platform has no credential store".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{AccountId, IdentityId, KeyId};
    use keyring_core::mock::Store as MockStore;

    use super::*;

    fn mock_store() -> keyring_core::Result<Arc<CredentialStore>> {
        Ok(MockStore::new()?)
    }

    fn unreachable_store() -> keyring_core::Result<Arc<CredentialStore>> {
        Err(Error::NoStorageAccess("the keychain is locked".into()))
    }

    #[test]
    fn a_password_is_kept_per_account_and_replaced() {
        let keychain = Keychain::new("FluxMail", mock_store);
        let ada = SecretSlot::Password(AccountId::new(1));
        let grace = SecretSlot::Password(AccountId::new(2));
        assert_eq!(keychain.get(ada).unwrap(), None);

        keychain.set(ada, "first").unwrap();
        keychain.set(grace, "other").unwrap();
        keychain.set(ada, "second").unwrap();

        assert_eq!(keychain.get(ada).unwrap().as_deref(), Some("second"));
        assert_eq!(keychain.get(grace).unwrap().as_deref(), Some("other"));
    }

    #[test]
    fn forgetting_a_secret_leaves_the_others_and_tolerates_none() {
        let keychain = Keychain::new("FluxMail", mock_store);
        let ada = SecretSlot::Password(AccountId::new(1));
        let grace = SecretSlot::Password(AccountId::new(2));
        keychain.set(ada, "first").unwrap();
        keychain.set(grace, "other").unwrap();

        keychain.delete(ada).unwrap();
        keychain.delete(ada).unwrap();

        assert_eq!(keychain.get(ada).unwrap(), None);
        assert_eq!(keychain.get(grace).unwrap().as_deref(), Some("other"));
    }

    #[test]
    fn each_kind_of_secret_has_its_own_slot_and_passwords_keep_the_old_name() {
        let keychain = Keychain::new("FluxMail", mock_store);
        let account = AccountId::new(7);
        let password = SecretSlot::Password(account);
        let refresh = SecretSlot::OAuthRefresh(account);
        let private_key = SecretSlot::PrivateKey(KeyId::new(7));
        let dkim = SecretSlot::DkimKey(IdentityId::new(7));
        let proxy = SecretSlot::ProxyPassword;
        // Seed the existing username directly, as it was stored before slots.
        Entry::new_in_store(&keychain.store().unwrap(), "FluxMail", "7")
            .unwrap()
            .set_password("old password")
            .unwrap();
        keychain.set(refresh, "refresh token").unwrap();
        keychain.set(private_key, "private key").unwrap();
        keychain.set(dkim, "dkim key").unwrap();
        keychain.set(proxy, "proxy password").unwrap();

        assert_eq!(
            keychain.get(password).unwrap().as_deref(),
            Some("old password")
        );
        assert_eq!(
            keychain.get(proxy).unwrap().as_deref(),
            Some("proxy password")
        );
        assert_eq!(
            keychain.get(refresh).unwrap().as_deref(),
            Some("refresh token")
        );
        assert_eq!(
            keychain.get(private_key).unwrap().as_deref(),
            Some("private key")
        );

        assert_eq!(keychain.get(dkim).unwrap().as_deref(), Some("dkim key"));

        keychain.delete(refresh).unwrap();
        assert_eq!(keychain.get(refresh).unwrap(), None);
        assert_eq!(
            keychain.get(password).unwrap().as_deref(),
            Some("old password")
        );
        assert_eq!(
            keychain.get(private_key).unwrap().as_deref(),
            Some("private key")
        );
    }

    #[test]
    fn a_store_that_will_not_open_fails_every_call() {
        let keychain = Keychain::new("FluxMail", unreachable_store);
        let ada = SecretSlot::Password(AccountId::new(1));
        assert!(keychain.get(ada).is_err());
        assert!(keychain.set(ada, "secret").is_err());
        assert!(keychain.delete(ada).is_err());
    }
}
