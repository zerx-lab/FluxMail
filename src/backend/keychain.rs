//! The device's credential store as the engine's [`Secrets`]: account
//! passwords live in the system keychain, never in the database.
//!
//! Each platform has one store: the Keychain on macOS, the protected-data
//! keychain on iOS, Credential Manager on Windows, the Secret Service
//! (GNOME Keyring, KWallet) on Linux and the Keystore-wrapped preferences on
//! Android. A platform without one fails every call rather than keeping
//! passwords somewhere unprotected.

use std::sync::{Arc, Mutex, PoisonError};

use fluxmail_engine::{Secrets, SecretsError};
use fluxmail_proto::AccountId;
use keyring_core::{CredentialStore, Entry, Error};

/// The service name every password is filed under; the user is the account.
const SERVICE: &str = "FluxMail";

/// Opens the platform's credential store.
type OpenStore = fn() -> keyring_core::Result<Arc<CredentialStore>>;

/// The system keychain, opened on first use: connecting to it may start a
/// daemon or fail, and an app with no configured account never needs it.
pub(crate) struct Keychain {
    open: OpenStore,
    store: Mutex<Option<Arc<CredentialStore>>>,
}

impl Keychain {
    /// The platform's own store.
    pub(crate) fn system() -> Self {
        Self::new(open_system_store)
    }

    fn new(open: OpenStore) -> Self {
        Self {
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

    fn entry(&self, account: AccountId) -> Result<Entry, SecretsError> {
        Entry::new_in_store(&self.store()?, SERVICE, &account.to_string())
            .map_err(SecretsError::new)
    }
}

impl Secrets for Keychain {
    fn password(&self, account: AccountId) -> Result<Option<String>, SecretsError> {
        match self.entry(account)?.get_password() {
            Ok(password) => Ok(Some(password)),
            Err(Error::NoEntry) => Ok(None),
            Err(error) => Err(SecretsError::new(error)),
        }
    }

    fn set_password(&self, account: AccountId, password: &str) -> Result<(), SecretsError> {
        self.entry(account)?
            .set_password(password)
            .map_err(SecretsError::new)
    }

    fn delete_password(&self, account: AccountId) -> Result<(), SecretsError> {
        match self.entry(account)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(SecretsError::new(error)),
        }
    }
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
        let keychain = Keychain::new(mock_store);
        let ada = AccountId::new(1);
        let grace = AccountId::new(2);
        assert_eq!(keychain.password(ada).unwrap(), None);

        keychain.set_password(ada, "first").unwrap();
        keychain.set_password(grace, "other").unwrap();
        keychain.set_password(ada, "second").unwrap();

        assert_eq!(keychain.password(ada).unwrap().as_deref(), Some("second"));
        assert_eq!(keychain.password(grace).unwrap().as_deref(), Some("other"));
    }

    #[test]
    fn forgetting_a_password_leaves_the_others_and_tolerates_none() {
        let keychain = Keychain::new(mock_store);
        let ada = AccountId::new(1);
        let grace = AccountId::new(2);
        keychain.set_password(ada, "first").unwrap();
        keychain.set_password(grace, "other").unwrap();

        keychain.delete_password(ada).unwrap();
        keychain.delete_password(ada).unwrap();

        assert_eq!(keychain.password(ada).unwrap(), None);
        assert_eq!(keychain.password(grace).unwrap().as_deref(), Some("other"));
    }

    #[test]
    fn a_store_that_will_not_open_fails_every_call() {
        let keychain = Keychain::new(unreachable_store);
        let ada = AccountId::new(1);
        assert!(keychain.password(ada).is_err());
        assert!(keychain.set_password(ada, "secret").is_err());
        assert!(keychain.delete_password(ada).is_err());
    }
}
