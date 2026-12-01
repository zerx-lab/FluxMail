use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_channel::{Receiver, Sender};
use fluxmail_proto::{Command, Event, NewAccount, Query, Response};

use crate::{Error, Storage, StorageError};

/// One engine instance: its storage and the subscribers to its events.
///
/// `Send + Sync`: share it as `Arc<Engine>` and call it from any thread.
/// [`query`](Self::query) and [`execute`](Self::execute) block on storage
/// I/O, so callers on a UI or async-executor thread move them to a blocking
/// thread first.
pub struct Engine {
    storage: Mutex<Box<dyn Storage>>,
    subscribers: Mutex<Vec<Sender<Event>>>,
}

impl Engine {
    /// The longest display name accepted, counted in Unicode scalar values.
    pub const MAX_DISPLAY_NAME_CHARS: usize = 128;

    pub fn new(storage: impl Storage + 'static) -> Self {
        Self {
            storage: Mutex::new(Box::new(storage)),
            subscribers: Mutex::new(Vec::new()),
        }
    }

    pub fn query(&self, query: Query) -> Result<Response, Error> {
        let storage = self.storage()?;
        match query {
            Query::Accounts => storage
                .accounts()
                .map(Response::Accounts)
                .map_err(Error::Storage),
        }
    }

    /// Applies `command`, then sends its events to every subscriber before
    /// returning. A refused command changes nothing and sends nothing.
    pub fn execute(&self, command: Command) -> Result<(), Error> {
        // The storage lock is held until the events are out, so subscribers
        // receive events in the order the changes were applied.
        let mut storage = self.storage()?;
        let event = match command {
            Command::AddAccount(account) => {
                let account = NewAccount {
                    display_name: display_name(&account.display_name)?,
                    address: account.address,
                };
                match storage.insert_account(&account) {
                    Ok(stored) => Event::AccountAdded(stored),
                    Err(StorageError::Duplicate) => {
                        return Err(Error::AccountExists(account.address));
                    }
                    Err(error) => return Err(Error::Storage(error)),
                }
            }
            Command::RemoveAccount { id } => {
                if !storage.delete_account(id).map_err(Error::Storage)? {
                    return Err(Error::AccountNotFound(id));
                }
                Event::AccountRemoved { id }
            }
        };
        self.publish(&event);
        Ok(())
    }

    /// Every event from now on, in the order the engine applied the changes.
    /// Dropping the receiver unsubscribes.
    pub fn subscribe(&self) -> Receiver<Event> {
        let (sender, receiver) = async_channel::unbounded();
        self.subscribers().push(sender);
        receiver
    }

    fn storage(&self) -> Result<MutexGuard<'_, Box<dyn Storage>>, Error> {
        self.storage.lock().map_err(|_| Error::Poisoned)
    }

    // A sender list stays valid whatever panicked while it was held, so a
    // poisoned lock is recovered rather than reported.
    fn subscribers(&self) -> MutexGuard<'_, Vec<Sender<Event>>> {
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, event: &Event) {
        // An unbounded channel only refuses an event once its receiver is
        // gone: that subscriber is dropped.
        self.subscribers()
            .retain(|subscriber| subscriber.try_send(event.clone()).is_ok());
    }
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("subscribers", &self.subscribers().len())
            .finish_non_exhaustive()
    }
}

/// The display name as stored: trimmed, bounded, free of control characters
/// (it ends up in message headers).
fn display_name(raw: &str) -> Result<String, Error> {
    let name = raw.trim();
    if name.chars().any(char::is_control) {
        return Err(Error::DisplayNameControlCharacters);
    }
    if name.chars().count() > Engine::MAX_DISPLAY_NAME_CHARS {
        return Err(Error::DisplayNameTooLong);
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{Account, AccountId, EmailAddress, Failure, FailureKind};

    use super::*;

    /// Storage with the same contract as the real ones: ids in insertion
    /// order, addresses unique without regard to case.
    #[derive(Default)]
    struct MemoryStorage {
        accounts: Vec<Account>,
        next_id: i64,
    }

    impl Storage for MemoryStorage {
        fn accounts(&self) -> Result<Vec<Account>, StorageError> {
            Ok(self.accounts.clone())
        }

        fn insert_account(&mut self, account: &NewAccount) -> Result<Account, StorageError> {
            let taken = self.accounts.iter().any(|existing| {
                existing
                    .address
                    .as_str()
                    .eq_ignore_ascii_case(account.address.as_str())
            });
            if taken {
                return Err(StorageError::Duplicate);
            }
            self.next_id += 1;
            let stored = Account {
                id: AccountId::new(self.next_id),
                display_name: account.display_name.clone(),
                address: account.address.clone(),
            };
            self.accounts.push(stored.clone());
            Ok(stored)
        }

        fn delete_account(&mut self, id: AccountId) -> Result<bool, StorageError> {
            let before = self.accounts.len();
            self.accounts.retain(|account| account.id != id);
            Ok(self.accounts.len() != before)
        }
    }

    fn engine() -> Engine {
        Engine::new(MemoryStorage::default())
    }

    fn add(display_name: &str, address: &str) -> Command {
        Command::AddAccount(NewAccount {
            display_name: display_name.to_owned(),
            address: EmailAddress::parse(address).unwrap(),
        })
    }

    fn accounts(engine: &Engine) -> Vec<Account> {
        let Response::Accounts(accounts) = engine.query(Query::Accounts).unwrap();
        accounts
    }

    #[test]
    fn engine_is_shareable_across_threads() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Engine>();
    }

    #[test]
    fn adding_an_account_stores_it_and_notifies_subscribers() {
        let engine = engine();
        let events = engine.subscribe();

        engine
            .execute(add("  Ada Lovelace ", "ada@example.com"))
            .unwrap();

        let stored = accounts(&engine);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].display_name, "Ada Lovelace");
        assert_eq!(
            events.try_recv().unwrap(),
            Event::AccountAdded(stored[0].clone())
        );
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn duplicate_address_is_a_conflict_without_events() {
        let engine = engine();
        engine.execute(add("", "ada@example.com")).unwrap();
        let events = engine.subscribe();

        let error = engine.execute(add("Again", "ADA@example.com")).unwrap_err();

        assert!(matches!(error, Error::AccountExists(_)));
        assert_eq!(Failure::from(error).kind, FailureKind::Conflict);
        assert!(events.try_recv().is_err());
        assert_eq!(accounts(&engine).len(), 1);
    }

    #[test]
    fn display_name_limits_are_enforced() {
        let engine = engine();
        let longest = "a".repeat(Engine::MAX_DISPLAY_NAME_CHARS);
        engine.execute(add(&longest, "ok@example.com")).unwrap();

        let too_long = "名".repeat(Engine::MAX_DISPLAY_NAME_CHARS + 1);
        let error = engine
            .execute(add(&too_long, "long@example.com"))
            .unwrap_err();
        assert!(matches!(error, Error::DisplayNameTooLong));

        let error = engine
            .execute(add("Eve\r\nBcc: x", "eve@example.com"))
            .unwrap_err();
        assert!(matches!(error, Error::DisplayNameControlCharacters));
        assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);

        assert_eq!(accounts(&engine).len(), 1);
    }

    #[test]
    fn removing_an_account_notifies_and_unknown_ids_are_not_found() {
        let engine = engine();
        engine.execute(add("", "ada@example.com")).unwrap();
        let id = accounts(&engine)[0].id;
        let events = engine.subscribe();

        engine.execute(Command::RemoveAccount { id }).unwrap();
        assert_eq!(events.try_recv().unwrap(), Event::AccountRemoved { id });
        assert!(accounts(&engine).is_empty());

        let error = engine.execute(Command::RemoveAccount { id }).unwrap_err();
        assert_eq!(Failure::from(error).kind, FailureKind::NotFound);
    }

    #[test]
    fn dropped_subscribers_are_pruned_and_others_keep_receiving() {
        let engine = engine();
        let kept = engine.subscribe();
        drop(engine.subscribe());

        engine.execute(add("", "ada@example.com")).unwrap();
        engine.execute(add("", "bob@example.com")).unwrap();

        assert_eq!(engine.subscribers().len(), 1);
        assert_eq!(kept.len(), 2);
    }
}
