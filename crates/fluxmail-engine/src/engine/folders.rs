//! Commands on mailboxes: create, rename, delete, empty, subscribe, and
//! reading older mail into one.
//!
//! A change applies to storage at once and is queued as an [`Op`] for the
//! account's server (see [`crate::ops`]), except on an account whose
//! folders live on this device only. A folder made here carries a
//! placeholder server name until its server has created it.

use fluxmail_proto::{AccountId, Event, MailboxId, MailboxRole, MessageId};

use super::Engine;
use super::place::{account_settings, announce_mailboxes};
use crate::driver::{self, Capability, Placement, Request};
use crate::ops::{self, Op};
use crate::shared::Locked;
use crate::{Error, MailboxRecord, MailboxUpdate, StorageError, StoredMailbox};

/// The longest folder name accepted, counted in Unicode scalar values.
const MAX_NAME_CHARS: usize = 255;

/// The name as stored: trimmed, non-empty, bounded, free of control
/// characters and of the characters that separate a path.
fn folder_name(raw: &str) -> Result<&str, Error> {
    let name = raw.trim();
    let bad = name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name
            .chars()
            .any(|ch| ch.is_control() || ch == '/' || ch == '\\');
    if bad {
        return Err(Error::InvalidMailboxName);
    }
    Ok(name)
}

impl Engine {
    /// Makes a folder called `name` under `parent` (top level when `None`),
    /// with `role` when it is to be a special folder.
    pub(super) fn create_mailbox(
        &self,
        account: AccountId,
        parent: Option<MailboxId>,
        name: &str,
        role: Option<MailboxRole>,
    ) -> Result<(), Error> {
        let name = folder_name(name)?;
        let mut storage = self.shared.lock()?;
        let settings = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
            .settings
            .ok_or(Error::AccountNotConfigured(account))?;
        let parent_row = match parent {
            Some(id) => {
                let row = storage.mailbox(id)?.ok_or(Error::MailboxNotFound(id))?;
                if row.mailbox.account != account {
                    return Err(Error::CrossAccount);
                }
                Some(row)
            }
            None => None,
        };
        let mut path = parent_row
            .as_ref()
            .map(|row| row.mailbox.path.clone())
            .unwrap_or_default();
        path.push(name.to_owned());
        if storage
            .mailboxes(Some(account))?
            .iter()
            .any(|stored| stored.mailbox.path == path)
        {
            return Err(Error::MailboxExists(path.join("/")));
        }
        let placement = driver::placement(&settings);
        let role = role.filter(|role| *role != MailboxRole::Other);
        if let Some(role) = role {
            if placement != Placement::Local
                && let Some(refusal) = driver::lacks(&settings, Capability::FolderRoles)
            {
                return Err(refusal);
            }
            if let Some(held) = storage
                .mailboxes(Some(account))?
                .into_iter()
                .find(|stored| stored.mailbox.role == role)
            {
                return Err(Error::MailboxExists(held.mailbox.path.join("/")));
            }
        }
        let stored = if placement == Placement::Local {
            storage.create_local_mailbox(account, path, role.unwrap_or(MailboxRole::Other))?
        } else {
            let record = MailboxRecord {
                remote: ops::placeholder_remote(&path),
                path: path.clone(),
                role: role.unwrap_or(MailboxRole::Other),
                subscribed: true,
                selectable: true,
                parent_remote: if driver::parent_by_id(&settings) {
                    parent_row.map(|row| row.remote)
                } else {
                    None
                },
            };
            match storage.insert_mailbox(account, &record) {
                Ok(stored) => stored,
                Err(StorageError::Duplicate) => return Err(Error::MailboxExists(path.join("/"))),
                Err(error) => return Err(error.into()),
            }
        };
        if placement != Placement::Local {
            let op = Op::CreateMailbox {
                mailbox: stored.mailbox.id,
                parent,
                name: name.to_owned(),
                role,
            };
            if let Err(error) = op.enqueue(&mut storage, account, self.shared.clock.now()) {
                // The server never hears of it: forget the folder.
                if let Err(undo) = storage.delete_mailbox(stored.mailbox.id) {
                    log::warn!("cannot take back the folder of a refused creation: {undo}");
                }
                return Err(error);
            }
        }
        announce_mailboxes(&mut storage, account)?;
        if placement != Placement::Local {
            self.shared.push_flags(account);
        }
        Ok(())
    }

    /// Renames the folder to `name` under `parent`, which moves it, with
    /// the folders below it.
    pub(super) fn rename_mailbox(
        &self,
        id: MailboxId,
        parent: Option<MailboxId>,
        name: &str,
    ) -> Result<(), Error> {
        let name = folder_name(name)?;
        let mut storage = self.shared.lock()?;
        let stored = storage.mailbox(id)?.ok_or(Error::MailboxNotFound(id))?;
        let account = stored.mailbox.account;
        if stored.mailbox.role == MailboxRole::Inbox {
            return Err(Error::MailboxUnusable(id));
        }
        if ops::is_placeholder(&stored.remote) {
            return Err(Error::MailboxBusy(id));
        }
        let parent_row = match parent {
            Some(parent) => {
                let row = storage
                    .mailbox(parent)?
                    .ok_or(Error::MailboxNotFound(parent))?;
                if row.mailbox.account != account {
                    return Err(Error::CrossAccount);
                }
                Some(row)
            }
            None => None,
        };
        let was = stored.mailbox.path.clone();
        let mut path = parent_row
            .as_ref()
            .map(|row| row.mailbox.path.clone())
            .unwrap_or_default();
        // A folder cannot go below itself.
        if path.starts_with(&was) {
            return Err(Error::MailboxUnusable(parent.unwrap_or(id)));
        }
        path.push(name.to_owned());
        if path == was {
            return Ok(());
        }
        let all = storage.mailboxes(Some(account))?;
        if all.iter().any(|other| other.mailbox.path == path) {
            return Err(Error::MailboxExists(path.join("/")));
        }
        let settings = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
            .settings
            .ok_or(Error::AccountNotConfigured(account))?;
        let placement = driver::placement(&settings);
        if placement != Placement::Local {
            Op::RenameMailbox {
                mailbox: id,
                parent,
                name: name.to_owned(),
                was: was.clone(),
            }
            .enqueue(&mut storage, account, self.shared.clock.now())?;
        }
        for below in &all {
            let Some(tail) = below
                .mailbox
                .path
                .strip_prefix(was.as_slice())
                .filter(|tail| !tail.is_empty())
            else {
                continue;
            };
            let mut moved = path.clone();
            moved.extend_from_slice(tail);
            let update = MailboxUpdate {
                path: Some(moved),
                ..MailboxUpdate::default()
            };
            storage.update_mailbox(below.mailbox.id, &update)?;
        }
        let update = MailboxUpdate {
            path: Some(path),
            parent_remote: driver::parent_by_id(&settings)
                .then(|| parent_row.map(|row| row.remote)),
            ..MailboxUpdate::default()
        };
        storage.update_mailbox(id, &update)?;
        announce_mailboxes(&mut storage, account)?;
        if placement != Placement::Local {
            self.shared.push_flags(account);
        }
        Ok(())
    }

    /// Deletes the folder, here and on the server. Its messages go with it,
    /// except on an account whose folders are labels (Gmail): deleting a
    /// label only takes it off its messages, which stay in All Mail and in
    /// their other labels, so they stay here as well.
    pub(super) fn delete_mailbox(&self, id: MailboxId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let stored = storage.mailbox(id)?.ok_or(Error::MailboxNotFound(id))?;
        let account = stored.mailbox.account;
        if stored.mailbox.role == MailboxRole::Inbox {
            return Err(Error::MailboxUnusable(id));
        }
        let settings = account_settings(&*storage, account)?;
        let placement = driver::placement(&settings);
        // A folder its server never made has nothing to delete there.
        let queued = placement != Placement::Local && !ops::is_placeholder(&stored.remote);
        if queued {
            Op::DeleteMailbox {
                remote: stored.remote,
            }
            .enqueue(&mut storage, account, self.shared.clock.now())?;
        }
        let mut removed = Vec::new();
        if driver::folders_are_labels(&settings) && stored.mailbox.role == MailboxRole::Other {
            removed = keep_labeled_messages(&mut storage, account, id)?;
        }
        removed.extend(storage.delete_mailbox(id)?.unwrap_or_default());
        if !removed.is_empty() {
            storage.publish(Event::MessagesRemoved { ids: removed });
        }
        announce_mailboxes(&mut storage, account)?;
        if queued {
            self.shared.push_flags(account);
        }
        Ok(())
    }

    /// Deletes every message of the folder, here and on the server.
    pub(super) fn empty_mailbox(&self, id: MailboxId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let stored = storage.mailbox(id)?.ok_or(Error::MailboxNotFound(id))?;
        let account = stored.mailbox.account;
        if !stored.mailbox.selectable {
            return Err(Error::MailboxUnusable(id));
        }
        let settings = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
            .settings
            .ok_or(Error::AccountNotConfigured(account))?;
        let placement = driver::placement(&settings);
        let queued = placement != Placement::Local && !ops::is_placeholder(&stored.remote);
        if queued && driver::parent_by_id(&settings) {
            let known: Vec<_> = storage
                .refs_in(id, 1..=crate::Uid::MAX)?
                .into_iter()
                .filter_map(|message| message.remote_id)
                .collect();
            let (known, snapshot) = if stored.sync_state.is_some()
                && usize::try_from(stored.mailbox.total) == Ok(known.len())
            {
                // The cache covers the folder, so freeze the selection now.
                (Vec::new(), Some(known))
            } else {
                (known, None)
            };
            Op::StoreExpunge {
                mailbox: id,
                known,
                snapshot,
            }
            .enqueue(&mut storage, account, self.shared.clock.now())?;
        } else if queued {
            // What the server holds now: the newest message stored, or what
            // the last status said it would number next.
            let newest = storage
                .newest_refs(id, 1)?
                .first()
                .map(|message| message.uid);
            let announced = stored
                .status
                .and_then(|status| status.uid_next)
                .map(|next| next.saturating_sub(1));
            let up_to = newest.max(announced).unwrap_or(0);
            if up_to > 0 {
                Op::Expunge { mailbox: id, up_to }.enqueue(
                    &mut storage,
                    account,
                    self.shared.clock.now(),
                )?;
            }
        }
        let removed = storage.clear_mailbox(id)?;
        storage.set_mailbox_counts(id, 0, 0)?;
        if !removed.is_empty() {
            storage.publish(Event::MessagesRemoved { ids: removed });
        }
        announce_mailboxes(&mut storage, account)?;
        if queued {
            self.shared.push_flags(account);
        }
        Ok(())
    }

    /// Subscribes to the folder, or unsubscribes from it. A protocol
    /// without subscriptions refuses before anything changes.
    pub(super) fn set_subscribed(&self, id: MailboxId, subscribed: bool) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let stored = storage.mailbox(id)?.ok_or(Error::MailboxNotFound(id))?;
        let account = stored.mailbox.account;
        let settings = account_settings(&*storage, account)?;
        if let Some(refusal) = driver::lacks(&settings, Capability::Subscriptions) {
            return Err(refusal);
        }
        if stored.mailbox.subscribed == subscribed {
            return Ok(());
        }
        let placement = driver::placement(&settings);
        let queued = placement != Placement::Local && !ops::is_placeholder(&stored.remote);
        if queued {
            Op::Subscribe {
                mailbox: id,
                subscribed,
            }
            .enqueue(&mut storage, account, self.shared.clock.now())?;
        }
        let update = MailboxUpdate {
            subscribed: Some(subscribed),
            ..MailboxUpdate::default()
        };
        storage.update_mailbox(id, &update)?;
        announce_mailboxes(&mut storage, account)?;
        if queued {
            self.shared.push_flags(account);
        }
        Ok(())
    }

    /// Colors the folder, or removes its color. The change shows at once
    /// and is queued for the server: IMAP keeps it as a mailbox annotation
    /// (METADATA, RFC 5464), Gmail as the label's color. A protocol without
    /// folder colors refuses before anything changes.
    pub(super) fn set_mailbox_color(
        &self,
        id: MailboxId,
        color: Option<&fluxmail_proto::MailboxColor>,
    ) -> Result<(), Error> {
        // The color goes in an annotation that joins its two parts with a
        // comma, and in a protocol line: neither may hold one of those.
        let fit =
            |part: &str| !part.is_empty() && !part.contains(|c: char| c == ',' || c.is_control());
        if color.is_some_and(|color| !fit(&color.text) || !fit(&color.background)) {
            return Err(Error::InvalidMailboxColor);
        }
        let mut storage = self.shared.lock()?;
        let stored = storage.mailbox(id)?.ok_or(Error::MailboxNotFound(id))?;
        let account = stored.mailbox.account;
        let settings = account_settings(&*storage, account)?;
        if let Some(refusal) = driver::lacks(&settings, Capability::MailboxColors) {
            return Err(refusal);
        }
        let color = color.cloned();
        if stored.mailbox.color == color {
            return Ok(());
        }
        Op::SetColor {
            mailbox: id,
            color: color.clone(),
            was: stored.mailbox.color,
        }
        .enqueue(&mut storage, account, self.shared.clock.now())?;
        storage.set_mailbox_color(id, color)?;
        announce_mailboxes(&mut storage, account)?;
        self.shared.push_flags(account);
        Ok(())
    }

    /// Has the folder's account read up to `count` messages older than the
    /// oldest stored one from its server.
    pub(super) fn fetch_older(&self, mailbox: MailboxId, count: u32) -> Result<(), Error> {
        let count = count.min(Self::MAX_PAGE_SIZE);
        let stored: StoredMailbox = self
            .shared
            .lock()?
            .mailbox(mailbox)?
            .ok_or(Error::MailboxNotFound(mailbox))?;
        if !stored.mailbox.selectable {
            return Err(Error::MailboxUnusable(mailbox));
        }
        // A folder on this device only has no server to ask.
        if count == 0 || stored.local || ops::is_placeholder(&stored.remote) {
            return Ok(());
        }
        self.shared
            .ask(stored.mailbox.account, Request::Older { mailbox, count })?
            .done()
    }
}

/// Files the messages of the label `label` under the account's All Mail,
/// where Gmail keeps them once the label is gone: a message that All Mail
/// holds already only loses the label (its copy in the label is dropped).
/// Returns the ids of the messages dropped. Without an All Mail folder
/// here the messages stay in the label, and go with it.
fn keep_labeled_messages(
    storage: &mut Locked<'_>,
    account: AccountId,
    label: MailboxId,
) -> Result<Vec<MessageId>, Error> {
    let Some(all) = storage
        .mailboxes(Some(account))?
        .into_iter()
        .find(|stored| stored.mailbox.role == MailboxRole::All && stored.mailbox.selectable)
    else {
        return Ok(Vec::new());
    };
    let ids: Vec<MessageId> = storage
        .refs_in(label, 1..=crate::Uid::MAX)?
        .into_iter()
        .map(|message| message.id)
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let relocated = storage.move_messages(&ids, all.mailbox.id, false)?;
    let unread = relocated
        .moved
        .iter()
        .filter(|summary| !summary.flags.seen)
        .count();
    ops::shift_counts(
        &mut **storage,
        all.mailbox.id,
        ops::count(relocated.moved.len()),
        ops::count(unread),
    )?;
    if !relocated.moved.is_empty() {
        storage.publish(Event::MessagesUpserted(relocated.moved));
    }
    Ok(relocated.dropped)
}
