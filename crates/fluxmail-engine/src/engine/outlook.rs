//! Outlook's own organizing: the Focused and Other tabs of the Inbox, and
//! the colors of categories (keywords). Both are the server's: a change is
//! made on the server first, and only what it accepted shows here.

use fluxmail_proto::{AccountId, Event, KeywordColor, KeywordHue, MessageId};

use super::Engine;
use super::place::{account_settings, by_account, place};
use crate::driver::{self, Capability, Request};
use crate::{Error, Storage};

/// The longest keyword accepted, counted in Unicode scalar values (Outlook
/// limits a category name to 255).
const MAX_KEYWORD_CHARS: usize = 255;

impl Engine {
    /// Moves messages to the Focused tab or the Other tab on their server,
    /// then stores that as their classification. Every message is looked up,
    /// and every account checked, before the first server is asked.
    pub(super) fn set_focused(&self, messages: Vec<MessageId>, focused: bool) -> Result<(), Error> {
        let groups = {
            let storage = self.shared.lock()?;
            let groups = by_account(place(&*storage, messages)?);
            for account in groups.keys() {
                ensure(&*storage, *account, Capability::FocusedInbox)?;
            }
            groups
        };
        for (account, placed) in groups {
            let mut remote = Vec::with_capacity(placed.len());
            let mut ids = Vec::with_capacity(placed.len());
            for message in placed {
                // A message made here and not yet stored on the server has
                // no classification to change.
                if let Some(id) = message.location.remote_id {
                    remote.push(id);
                    ids.push(message.id);
                }
            }
            if remote.is_empty() {
                continue;
            }
            self.shared
                .ask(account, Request::SetFocused { remote, focused })?;
            let changes: Vec<_> = ids.into_iter().map(|id| (id, Some(focused))).collect();
            let mut storage = self.shared.lock()?;
            let changed = storage.set_focused(&changes)?;
            if !changed.is_empty() {
                storage.publish(Event::MessagesUpserted(changed));
            }
        }
        Ok(())
    }

    /// The colors the account's server gives its keywords.
    pub(super) fn keyword_colors(&self, account: AccountId) -> Result<Vec<KeywordColor>, Error> {
        ensure(&*self.shared.lock()?, account, Capability::KeywordColors)?;
        self.shared
            .ask(account, Request::KeywordColors)?
            .keyword_colors()
    }

    /// Gives a keyword a color on the account's server.
    pub(super) fn set_keyword_color(
        &self,
        account: AccountId,
        keyword: String,
        color: KeywordHue,
    ) -> Result<(), Error> {
        let keyword = keyword.trim().to_owned();
        if keyword.is_empty()
            || keyword.chars().count() > MAX_KEYWORD_CHARS
            || keyword.chars().any(char::is_control)
        {
            return Err(Error::InvalidKeyword(keyword));
        }
        ensure(&*self.shared.lock()?, account, Capability::KeywordColors)?;
        self.shared
            .ask(account, Request::SetKeywordColor { keyword, color })
            .map(drop)
    }
}

/// Refuses an account whose protocol lacks `capability`, without
/// connecting.
fn ensure(storage: &dyn Storage, account: AccountId, capability: Capability) -> Result<(), Error> {
    match driver::lacks(&account_settings(storage, account)?, capability) {
        Some(refusal) => Err(refusal),
        None => Ok(()),
    }
}
