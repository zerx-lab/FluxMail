//! Saved searches, which the sidebar lists as smart folders.

use fluxmail_proto::{Command, SavedSearch, SavedSearchId, Search};

use super::{Message, Store};

impl Store {
    /// Every saved search, in the engine's order (tracked where read).
    pub(crate) fn saved_searches(self) -> Vec<SavedSearch> {
        self.saved_searches.get()
    }

    /// The saved search with `id`, if it still exists (tracked where read).
    pub(crate) fn saved_search(self, id: SavedSearchId) -> Option<SavedSearch> {
        self.saved_searches
            .with(|searches| searches.iter().find(|saved| saved.id == id).cloned())
    }

    /// Keeps a search under `name`.
    pub(crate) async fn add_saved_search(
        self,
        name: String,
        search: Search,
    ) -> Result<(), Message> {
        self.send_saved(Command::AddSavedSearch { name, search })
            .await
    }

    /// Replaces a saved search's name and search.
    pub(crate) async fn update_saved_search(
        self,
        id: SavedSearchId,
        name: String,
        search: Search,
    ) -> Result<(), Message> {
        self.send_saved(Command::UpdateSavedSearch { id, name, search })
            .await
    }

    /// Forgets a saved search.
    pub(crate) async fn remove_saved_search(self, id: SavedSearchId) -> Result<(), Message> {
        self.send(Command::RemoveSavedSearch { id }).await
    }

    async fn send_saved(self, command: Command) -> Result<(), Message> {
        self.send(command).await.map_err(|error| match error {
            Message::Conflict => Message::Label("mail.smart.name_taken"),
            other => other,
        })
    }
}
