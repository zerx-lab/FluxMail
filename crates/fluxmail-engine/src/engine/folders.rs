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
use crate::ops::{self, Fingerprint, Op};
use crate::shared::Locked;
use crate::{
    Error, MailboxRecord, MailboxUpdate, MessageLocation, Storage, StorageError, StoredMailbox,
};

/// The longest folder name accepted, counted in Unicode scalar values.
const MAX_NAME_CHARS: usize = 255;

/// The name as stored: trimmed, non-empty, bounded, free of control
/// characters and of the characters that separate a path.
pub(super) fn folder_name(raw: &str) -> Result<&str, Error> {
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

/// The messages in `mailbox` that are moving to another account: until that
/// account's server holds the copy, the original is all there is of one.
fn leaving(
    storage: &dyn Storage,
    mailbox: MailboxId,
) -> Result<Vec<(MessageId, MessageLocation)>, Error> {
    let mut leaving = Vec::new();
    for id in ops::in_flight(storage)? {
        if let Some(location) = storage.message_location(id)?
            && location.mailbox == mailbox
        {
            leaving.push((id, location));
        }
    }
    Ok(leaving)
}

/// [`Storage::clear_mailbox`] for all messages but `staying`.
fn clear_except(
    storage: &mut Locked<'_>,
    account: AccountId,
    mailbox: MailboxId,
    staying: &[(MessageId, MessageLocation)],
) -> Result<Vec<MessageId>, Error> {
    let arriving = ops::arriving(&**storage, account, mailbox)?;
    let removed: Vec<MessageId> = storage
        .refs_in(mailbox, 1..=crate::Uid::MAX)?
        .into_iter()
        .map(|message| message.id)
        .chain(
            storage
                .summaries(&arriving)?
                .into_iter()
                .filter(|message| message.mailbox == mailbox)
                .map(|message| message.id),
        )
        .filter(|id| !staying.iter().any(|(staying, _)| staying == id))
        .collect();
    storage.delete_messages(&removed)?;
    storage.set_mailbox_sync_state(mailbox, None)?;
    Ok(removed)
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
            ops::renaming(&mut *storage, &stored, parent, name)?.enqueue(
                &mut storage,
                account,
                self.shared.clock.now(),
            )?;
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
        if let Some((busy, _)) = leaving(&*storage, id)?.first() {
            return Err(Error::MessageBusy(*busy));
        }
        let settings = account_settings(&*storage, account)?;
        let placement = driver::placement(&settings);
        // A folder its server never made has nothing to delete there.
        let queued = placement != Placement::Local && !ops::is_placeholder(&stored.remote);
        if queued {
            ops::deletion(&mut *storage, &stored)?.enqueue(
                &mut storage,
                account,
                self.shared.clock.now(),
            )?;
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

    /// Deletes every message of the folder, here and on the server, except
    /// those that are moving to another account.
    pub(super) fn empty_mailbox(&self, id: MailboxId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let stored = storage.mailbox(id)?.ok_or(Error::MailboxNotFound(id))?;
        let account = stored.mailbox.account;
        if !stored.mailbox.selectable {
            return Err(Error::MailboxUnusable(id));
        }
        let staying = leaving(&*storage, id)?;
        let settings = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
            .settings
            .ok_or(Error::AccountNotConfigured(account))?;
        let placement = driver::placement(&settings);
        let made = !ops::is_placeholder(&stored.remote);
        let mut queued = placement != Placement::Local && made;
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
                keep: staying
                    .iter()
                    .filter_map(|(_, location)| location.remote_id.clone())
                    .collect(),
            }
            .enqueue(&mut storage, account, self.shared.clock.now())?;
        } else if placement != Placement::Local && !driver::parent_by_id(&settings) {
            // What the server holds now.
            let numbered = ops::numbered(&*storage, &stored)?;
            let up_to = numbered.map_or(0, |(_, up_to)| up_to);
            // Messages on their way here get uids above that, or go to a
            // folder that is itself still to be made.
            let mut arriving = Vec::new();
            for message in ops::arriving(&*storage, account, id)? {
                arriving.extend(Fingerprint::of(&*storage, message)?);
            }
            queued = up_to > 0 || !arriving.is_empty();
            if queued {
                Op::Expunge {
                    mailbox: id,
                    up_to,
                    uid_validity: numbered.map(|(uid_validity, _)| uid_validity),
                    arriving,
                    keep: staying.iter().map(|(_, location)| location.uid).collect(),
                }
                .enqueue(&mut storage, account, self.shared.clock.now())?;
            }
        }
        let removed = if staying.is_empty() {
            storage.clear_mailbox(id)?
        } else {
            clear_except(&mut storage, account, id, &staying)?
        };
        let unread = staying
            .iter()
            .filter(|(_, location)| !location.flags.seen)
            .count();
        storage.set_mailbox_counts(
            id,
            u32::try_from(staying.len()).unwrap_or(u32::MAX),
            u32::try_from(unread).unwrap_or(u32::MAX),
        )?;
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
    super::moves::announce_handoffs(storage, relocated.marked, relocated.relinked)?;
    Ok(relocated.dropped)
}
