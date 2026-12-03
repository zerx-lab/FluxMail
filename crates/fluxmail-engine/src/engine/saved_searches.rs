//! Saved searches: searches kept under a name, which a client lists as smart
//! folders and runs with [`Query::Search`](fluxmail_proto::Query::Search).

use fluxmail_proto::{Event, SavedSearch, SavedSearchId, Search};

use super::Engine;
use crate::shared::Shared;
use crate::{Error, StorageError};

/// How many characters a name may have.
const MAX_NAME_CHARS: usize = 256;

impl Engine {
    pub(super) fn saved_searches(&self) -> Result<Vec<SavedSearch>, Error> {
        Ok(self.shared.lock()?.saved_searches()?)
    }

    pub(super) fn add_saved_search(&self, name: &str, search: Search) -> Result<(), Error> {
        let name = checked_name(name)?;
        let search = Search {
            cursor: None,
            ..search
        };
        self.shared
            .lock()?
            .insert_saved_search(name, &search)
            .map_err(|error| named(error, name))?;
        announce(&self.shared)
    }

    pub(super) fn update_saved_search(
        &self,
        id: SavedSearchId,
        name: &str,
        search: Search,
    ) -> Result<(), Error> {
        let name = checked_name(name)?;
        let search = Search {
            cursor: None,
            ..search
        };
        self.shared
            .lock()?
            .update_saved_search(id, name, &search)
            .map_err(|error| named(error, name))?
            .ok_or(Error::SavedSearchNotFound(id))?;
        announce(&self.shared)
    }

    pub(super) fn remove_saved_search(&self, id: SavedSearchId) -> Result<(), Error> {
        if !self.shared.lock()?.delete_saved_search(id)? {
            return Err(Error::SavedSearchNotFound(id));
        }
        announce(&self.shared)
    }
}

/// `name` trimmed, when it can name a saved search.
fn checked_name(name: &str) -> Result<&str, Error> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::InvalidSearch(
            "a saved search needs a name".to_owned(),
        ));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(Error::InvalidSearch(format!(
            "the name of a saved search is longer than {MAX_NAME_CHARS} characters"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(Error::InvalidSearch(
            "the name of a saved search contains control characters".to_owned(),
        ));
    }
    Ok(name)
}

/// A name another saved search holds is a conflict; any other failure is
/// the storage's.
fn named(error: StorageError, name: &str) -> Error {
    match error {
        StorageError::Duplicate => Error::SavedSearchExists(name.to_owned()),
        other => other.into(),
    }
}

/// Tells the subscribers the saved searches as they are now.
fn announce(shared: &Shared) -> Result<(), Error> {
    let storage = shared.lock()?;
    storage.publish(Event::SavedSearchesChanged(storage.saved_searches()?));
    Ok(())
}

#[cfg(test)]
mod tests;
