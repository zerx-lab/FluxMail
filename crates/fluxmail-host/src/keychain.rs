//! The device's credential store as the engine's [`Secrets`]: account
//! passwords, OAuth refresh tokens and private keys live in the system
//! keychain, never in the database.
//!
//! Each platform has one store: the Keychain on macOS, the protected-data
//! keychain on iOS, Credential Manager on Windows, the Secret Service
//! (GNOME Keyring, KWallet) on Linux and the Keystore-wrapped preferences on
//! Android. A platform without one fails every call rather than keeping
//! passwords somewhere unprotected.
//!
//! Credential Manager keeps no more than 2560 bytes in one entry, less than
//! a private key or some refresh tokens take. A secret too long for one is
//! split there: numbered entries hold the parts, and the main entry a header
//! that names them. There are two sets of parts, and a new value goes to the
//! one not in use before the header changes over, so that an interruption
//! leaves either the old secret or the new one, never some of each.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use fluxmail_engine::{SecretSlot, Secrets, SecretsError};
use keyring_core::{CredentialStore, Entry, Error};

/// Opens the platform's credential store.
type OpenStore = fn() -> keyring_core::Result<Arc<CredentialStore>>;

/// The most one entry of the platform's store holds, in UTF-16 units; `None`
/// where a secret fits whatever its length. Windows limits an entry to
/// `CRED_MAX_CREDENTIAL_BLOB_SIZE` (2560) bytes and keeps text as UTF-16.
const ENTRY_LIMIT: Option<usize> = if cfg!(target_os = "windows") {
    Some(1280)
} else {
    None
};

/// The keychain user of the FluxMail account's token.
const CLOUD_USER: &str = "fluxmail-cloud";

/// How the header of a split secret begins. A secret that itself begins so is
/// split whatever its length, and never mistaken for a header.
const HEADER: &str = "\u{1}fluxmail-parts:";

/// The two sets of parts a split secret alternates between.
const SETS: [&str; 2] = ["a", "b"];

/// The system keychain, opened on first use: connecting to it may start a
/// daemon or fail, and an app with no configured account never needs it.
pub struct Keychain {
    /// The service name every secret is filed under; the user names the slot
    /// (see [`user`]). Two programs with their own databases number their
    /// accounts alike, so each has its own.
    service: &'static str,
    open: OpenStore,
    store: Mutex<Option<Arc<CredentialStore>>>,
    /// See [`ENTRY_LIMIT`].
    limit: Option<usize>,
    /// Held over every call where secrets may be split, so that nobody reads
    /// the parts while they are replaced.
    splitting: Mutex<()>,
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

    /// The token of the FluxMail account the app is signed in to. It is the
    /// app's own, not one of the engine's secrets.
    pub fn cloud_token(&self) -> Result<Option<String>, SecretsError> {
        self.read(CLOUD_USER)
    }

    /// Keeps `token` for [`cloud_token`](Self::cloud_token), or forgets the
    /// one there.
    pub fn set_cloud_token(&self, token: Option<&str>) -> Result<(), SecretsError> {
        match token {
            Some(token) => self.write(CLOUD_USER, token),
            None => self.remove(CLOUD_USER),
        }
    }

    fn new(service: &'static str, open: OpenStore) -> Self {
        Self {
            service,
            open,
            store: Mutex::new(None),
            limit: ENTRY_LIMIT,
            splitting: Mutex::new(()),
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

    fn entry(&self, user: &str) -> Result<Entry, SecretsError> {
        Entry::new_in_store(&self.store()?, self.service, user).map_err(SecretsError::new)
    }

    fn read(&self, user: &str) -> Result<Option<String>, SecretsError> {
        match self.entry(user)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(Error::NoEntry) => Ok(None),
            Err(error) => Err(SecretsError::new(error)),
        }
    }

    fn write(&self, user: &str, value: &str) -> Result<(), SecretsError> {
        self.entry(user)?
            .set_password(value)
            .map_err(SecretsError::new)
    }

    fn remove(&self, user: &str) -> Result<(), SecretsError> {
        match self.entry(user)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(SecretsError::new(error)),
        }
    }

    /// Keeps other calls out while this one works on several entries.
    fn exclusive(&self) -> Option<MutexGuard<'_, ()>> {
        self.limit.map(|_| {
            self.splitting
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        })
    }

    /// The secret in the parts a header names. Without all of them it is as
    /// lost as one whose only entry somebody deleted.
    fn join(&self, user: &str, header: &Header) -> Result<Option<String>, SecretsError> {
        let mut secret = String::new();
        for index in 0..header.count {
            let Some(part) = self.read(&part_user(user, header.set, index))? else {
                log::warn!("part {index} of the secret {user} is missing from the keychain");
                return Ok(None);
            };
            secret.push_str(&part);
        }
        Ok(Some(secret))
    }

    /// Stores `value` in the parts not in use, then has the header name them.
    fn split(&self, user: &str, value: &str, limit: usize) -> Result<(), SecretsError> {
        let current = self.read(user)?.as_deref().and_then(Header::parse);
        let [first, second] = SETS;
        let set = if current.is_some_and(|header| header.set == first) {
            second
        } else {
            first
        };
        self.clear(user, set)?;
        self.write_parts(user, set, value, limit)
    }

    /// Stores `value` in the parts of `set`, then the header that names them.
    fn write_parts(
        &self,
        user: &str,
        set: &str,
        value: &str,
        limit: usize,
    ) -> Result<(), SecretsError> {
        let parts = parts(value, limit);
        for (index, part) in parts.iter().enumerate() {
            self.write(&part_user(user, set, index), part)?;
        }
        let count = parts.len();
        self.write(user, &format!("{HEADER}{set}:{count}"))
    }

    /// Deletes a set of parts, the last one first: what an interruption
    /// leaves then still begins at the first, where the next call looks.
    fn clear(&self, user: &str, set: &str) -> Result<(), SecretsError> {
        let mut count = 0;
        while self.read(&part_user(user, set, count))?.is_some() {
            count += 1;
        }
        for index in (0..count).rev() {
            self.remove(&part_user(user, set, index))?;
        }
        Ok(())
    }

    /// Deletes the parts that the main entry does not name: those a new value
    /// has replaced, or an interruption left. The secret is whole whatever
    /// becomes of them, and the next change tries again.
    fn clear_replaced(&self, user: &str) -> Result<(), SecretsError> {
        let current = self.read(user)?.as_deref().and_then(Header::parse);
        for set in SETS {
            if current.as_ref().is_none_or(|header| header.set != set) {
                self.clear(user, set)?;
            }
        }
        Ok(())
    }
}

/// What the main entry of a split secret holds.
struct Header {
    set: &'static str,
    count: usize,
}

impl Header {
    fn parse(value: &str) -> Option<Self> {
        let (set, count) = value.strip_prefix(HEADER)?.split_once(':')?;
        Some(Self {
            set: SETS.into_iter().find(|known| *known == set)?,
            count: count.parse().ok()?,
        })
    }
}

/// The keychain user one part of a split secret is filed under.
fn part_user(user: &str, set: &str, index: usize) -> String {
    format!("{user}#{set}{index}")
}

/// `value` in pieces of at most `limit` UTF-16 units, each whole characters.
fn parts(value: &str, limit: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = value;
    while !rest.is_empty() {
        let mut units = 0;
        let end = rest
            .char_indices()
            .find(|(_, character)| {
                units += character.len_utf16();
                units > limit
            })
            .map_or(rest.len(), |(at, _)| at);
        let (part, after) = rest.split_at(end);
        parts.push(part);
        rest = after;
    }
    parts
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
        let user = user(slot);
        let _exclusive = self.exclusive();
        let value = self.read(&user)?;
        let header = self
            .limit
            .and_then(|_| value.as_deref().and_then(Header::parse));
        match header {
            Some(header) => self.join(&user, &header),
            None => Ok(value),
        }
    }

    fn set(&self, slot: SecretSlot, value: &str) -> Result<(), SecretsError> {
        let user = user(slot);
        let Some(limit) = self.limit else {
            return self.write(&user, value);
        };
        let _exclusive = self.exclusive();
        if value.encode_utf16().count() > limit || value.starts_with(HEADER) {
            self.split(&user, value, limit)?;
        } else {
            self.write(&user, value)?;
        }
        if let Err(error) = self.clear_replaced(&user) {
            log::warn!("cannot delete the replaced parts of the secret {user}: {error}");
        }
        Ok(())
    }

    fn delete(&self, slot: SecretSlot) -> Result<(), SecretsError> {
        let user = user(slot);
        let Some(limit) = self.limit else {
            return self.remove(&user);
        };
        let _exclusive = self.exclusive();
        self.clear_replaced(&user)?;
        let value = self.read(&user)?;
        let Some(header) = value.as_deref().and_then(Header::parse) else {
            return self.remove(&user);
        };
        let secret = self.join(&user, &header)?;
        self.remove(&user)?;
        let Err(error) = self.clear(&user, header.set) else {
            return Ok(());
        };
        // Whoever hears that it was not deleted goes on using it.
        if let Some(secret) = secret
            && let Err(failure) = self.write_parts(&user, header.set, &secret, limit)
        {
            log::warn!("cannot put the secret {user} back: {failure}");
        }
        Err(error)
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
    use android_native_keyring_store::Store;

    open_or_start_over(
        || Ok(Store::new()?),
        || Store::delete(&std::collections::HashMap::new()),
    )
}

/// How the Android store says that its file holds secrets but the Keystore
/// has no key for them. Other damage has the same error with another text.
#[cfg(any(target_os = "android", test))]
const KEY_LOST: &str = "Keystore key \"keyring-default\" is missing";

/// Opens the store. A phone set up from a backup has the file of the old one,
/// whose Keystore key never left it: nothing can read those secrets again, and
/// the store refuses new ones until the file is deleted. Any other failure may
/// pass, so it deletes nothing.
#[cfg(any(target_os = "android", test))]
fn open_or_start_over(
    open: impl Fn() -> keyring_core::Result<Arc<CredentialStore>>,
    delete: impl FnOnce() -> keyring_core::Result<bool>,
) -> keyring_core::Result<Arc<CredentialStore>> {
    match open() {
        Err(Error::BadStoreFormat(reason)) if reason == KEY_LOST => {
            log::warn!("the saved secrets came without their key and are deleted: {reason}");
            delete()?;
            open()
        }
        opened => opened,
    }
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
    use std::{
        any::Any,
        collections::HashMap,
        sync::atomic::{AtomicBool, Ordering},
    };

    use fluxmail_proto::{AccountId, IdentityId, KeyId};
    use keyring_core::{
        Credential,
        api::{CredentialApi, CredentialStoreApi},
        mock::Store as MockStore,
    };

    use super::*;

    type Saved = Arc<Mutex<HashMap<String, String>>>;

    /// A store with the limit of Windows' Credential Manager. It also fails
    /// to save anything with a `!` in it, and to delete anything with a `?`.
    struct Limited(Saved);

    struct LimitedEntry {
        user: String,
        saved: Saved,
    }

    impl CredentialStoreApi for Limited {
        fn vendor(&self) -> String {
            "test".to_owned()
        }

        fn id(&self) -> String {
            "limited".to_owned()
        }

        fn build(
            &self,
            _: &str,
            user: &str,
            _: Option<&HashMap<&str, &str>>,
        ) -> keyring_core::Result<Entry> {
            Ok(Entry::new_with_credential(Arc::new(LimitedEntry {
                user: user.to_owned(),
                saved: Arc::clone(&self.0),
            })))
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    impl CredentialApi for LimitedEntry {
        fn set_secret(&self, secret: &[u8]) -> keyring_core::Result<()> {
            let secret = String::from_utf8(secret.to_vec()).unwrap();
            if secret.encode_utf16().count() * 2 > 2560 {
                return Err(Error::TooLong("password".to_owned(), 2560));
            }
            if secret.contains('!') {
                return Err(Error::NoStorageAccess("interrupted".into()));
            }
            self.saved.lock().unwrap().insert(self.user.clone(), secret);
            Ok(())
        }

        fn get_secret(&self) -> keyring_core::Result<Vec<u8>> {
            let saved = self.saved.lock().unwrap();
            let secret = saved.get(&self.user).ok_or(Error::NoEntry)?;
            Ok(secret.clone().into_bytes())
        }

        fn delete_credential(&self) -> keyring_core::Result<()> {
            let mut saved = self.saved.lock().unwrap();
            let secret = saved.get(&self.user).ok_or(Error::NoEntry)?;
            if secret.contains('?') {
                return Err(Error::NoStorageAccess("interrupted".into()));
            }
            saved.remove(&self.user);
            Ok(())
        }

        fn get_credential(&self) -> keyring_core::Result<Option<Arc<Credential>>> {
            Ok(None)
        }

        fn get_specifiers(&self) -> Option<(String, String)> {
            None
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn limited_store() -> keyring_core::Result<Arc<CredentialStore>> {
        Ok(Arc::new(Limited(Saved::default())))
    }

    /// The keychain as it is on Windows, and what its store holds.
    fn limited() -> (Keychain, Saved) {
        let keychain = Keychain {
            limit: Some(1280),
            ..Keychain::new("FluxMail", limited_store)
        };
        let store = keychain.store().unwrap();
        let Limited(saved) = store.as_any().downcast_ref::<Limited>().unwrap();
        let saved = Arc::clone(saved);
        (keychain, saved)
    }

    #[test]
    fn a_secret_longer_than_an_entry_is_kept_whole_and_leaves_nothing_behind() {
        let (keychain, saved) = limited();
        let slot = SecretSlot::PrivateKey(KeyId::new(7));
        // One entry, as it was stored before secrets were split.
        saved
            .lock()
            .unwrap()
            .insert("key-7".to_owned(), "old key".to_owned());
        assert_eq!(keychain.get(slot).unwrap().as_deref(), Some("old key"));

        // Wide characters fall on both sides of where it is split.
        let long = format!("x{}", "密🔑".repeat(1200));
        let longer = "k".repeat(8 * 1024);
        for secret in [&long, &longer, &long] {
            keychain.set(slot, secret).unwrap();
            assert_eq!(keychain.get(slot).unwrap().as_ref(), Some(secret));
        }
        // What looks like a header is a secret like any other.
        let posing = format!("{HEADER}a:1");
        keychain.set(slot, &posing).unwrap();
        assert_eq!(keychain.get(slot).unwrap(), Some(posing));

        keychain.set(slot, &longer).unwrap();
        keychain.set(slot, "short").unwrap();
        assert_eq!(keychain.get(slot).unwrap().as_deref(), Some("short"));
        assert_eq!(saved.lock().unwrap().len(), 1);

        keychain.set(slot, &long).unwrap();
        keychain.delete(slot).unwrap();
        assert_eq!(keychain.get(slot).unwrap(), None);
        assert!(saved.lock().unwrap().is_empty());
    }

    #[test]
    fn an_interrupted_overwrite_leaves_the_old_secret_whole() {
        let (keychain, saved) = limited();
        let slot = SecretSlot::OAuthRefresh(AccountId::new(1));
        let old = "o".repeat(5000);
        keychain.set(slot, &old).unwrap();

        // The last part cannot be written; the ones before it were.
        let broken = format!("{}!", "n".repeat(6000));
        for _ in 0..2 {
            keychain.set(slot, &broken).unwrap_err();
            assert_eq!(keychain.get(slot).unwrap().as_ref(), Some(&old));
        }

        let new = "n".repeat(3000);
        keychain.set(slot, &new).unwrap();
        assert_eq!(keychain.get(slot).unwrap(), Some(new));
        // Three parts and the header: nothing of the others is left.
        assert_eq!(saved.lock().unwrap().len(), 4);
    }

    #[test]
    fn a_secret_that_could_not_be_deleted_is_still_whole() {
        let (keychain, saved) = limited();
        let slot = SecretSlot::PrivateKey(KeyId::new(7));
        // The first part cannot be deleted; the ones after it go before it.
        let secret = format!("?{}", "k".repeat(3000));
        keychain.set(slot, &secret).unwrap();
        for _ in 0..2 {
            keychain.delete(slot).unwrap_err();
            assert_eq!(keychain.get(slot).unwrap().as_ref(), Some(&secret));
        }
        // Three parts and the header.
        assert_eq!(saved.lock().unwrap().len(), 4);
    }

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
    fn a_store_whose_key_stayed_on_another_phone_takes_new_passwords() {
        static DELETED: AtomicBool = AtomicBool::new(false);
        fn restored_store() -> keyring_core::Result<Arc<CredentialStore>> {
            open_or_start_over(
                || {
                    if DELETED.load(Ordering::Relaxed) {
                        mock_store()
                    } else {
                        Err(Error::BadStoreFormat(KEY_LOST.to_owned()))
                    }
                },
                || {
                    DELETED.store(true, Ordering::Relaxed);
                    Ok(true)
                },
            )
        }
        let keychain = Keychain::new("FluxMail", restored_store);
        let ada = SecretSlot::Password(AccountId::new(1));
        assert_eq!(keychain.get(ada).unwrap(), None);
        keychain.set(ada, "again").unwrap();
        assert_eq!(keychain.get(ada).unwrap().as_deref(), Some("again"));
    }

    #[test]
    fn a_store_that_fails_with_its_key_in_place_is_not_deleted() {
        let failures: [fn() -> Error; 3] = [
            || Error::BadStoreFormat("Invalid configuration".to_owned()),
            || Error::BadStoreFormat("Encryption key already exists".to_owned()),
            || Error::NoStorageAccess("the keychain is locked".into()),
        ];
        for failure in failures {
            let mut deleted = false;
            let opened = open_or_start_over(
                || Err(failure()),
                || {
                    deleted = true;
                    Ok(true)
                },
            );
            assert!(opened.is_err());
            assert!(!deleted, "{}", failure());
        }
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
