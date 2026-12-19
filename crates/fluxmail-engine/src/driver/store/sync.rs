//! Folder discovery and checkpointed object deltas.

use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;

use fluxmail_proto::{MailboxRole, MessageId, MessageSummary};
use serde::{Deserialize, Serialize};

use super::{
    Protected, Round, Step, announce_mailboxes, announce_removals, announce_upserts, protocol,
};
use crate::driver::unread;
use crate::engine::{junk, notify};
use crate::ops::{self, Op};
use crate::shared::{Locked, Shared, Signals};
use crate::{
    Delta, Error, MailboxAccess, MailboxRecord, NewMessage, RemoteError, RemoteErrorKind,
    RemoteFolder, RemoteItem, StorageError, StoredMailbox, ThreadLinks, Uid, roles,
};

// Distinguish a locally wrapped reset checkpoint from an opaque server state.
const RESET: &str = "\u{1}reset:";

#[derive(Deserialize, Serialize)]
struct Reset {
    state: String,
    stale: BTreeSet<MessageId>,
}

impl Round<'_, '_, '_> {
    pub(super) fn store_folders(&self, folders: Vec<RemoteFolder>) -> Result<(), Error> {
        let account = self.ctx.account;
        let mut storage = self.ctx.lock()?;
        let existing = storage.mailboxes(Some(account))?;
        let queued = ops::queued(&mut *storage, account)?;
        let by_remote: HashMap<_, _> = folders
            .iter()
            .map(|folder| (folder.id.as_str(), folder))
            .collect();
        let mut records = Vec::with_capacity(folders.len());
        for folder in &folders {
            if queued
                .iter()
                .any(|(_, op)| matches!(op, Op::DeleteMailbox { remote } if remote == &folder.id))
            {
                continue;
            }
            let parent = folder.parent.clone();
            let path = folder_path(folder, &by_remote)?;
            let mut record = MailboxRecord {
                role: folder.role.unwrap_or_else(|| roles::by_name(&path)),
                remote: folder.id.clone(),
                path,
                selectable: true,
                subscribed: folder.subscribed,
                parent_remote: parent,
            };
            if let Some(stored) = existing.iter().find(|stored| stored.remote == folder.id) {
                for (_, op) in &queued {
                    match op {
                        Op::RenameMailbox { mailbox, .. } if *mailbox == stored.mailbox.id => {
                            record.path.clone_from(&stored.mailbox.path);
                            record.parent_remote.clone_from(&stored.parent_remote);
                        }
                        Op::Subscribe { mailbox, .. } if *mailbox == stored.mailbox.id => {
                            record.subscribed = stored.mailbox.subscribed;
                        }
                        _ => {}
                    }
                }
                // An optimistic rename changes descendants' paths as well.
                if queued.iter().any(|(_, op)| match op {
                    Op::RenameMailbox { mailbox, .. } => existing
                        .iter()
                        .find(|candidate| candidate.mailbox.id == *mailbox)
                        .is_some_and(|parent| {
                            stored.mailbox.path.starts_with(&parent.mailbox.path)
                        }),
                    _ => false,
                }) {
                    record.path.clone_from(&stored.mailbox.path);
                }
            }
            records.push(record);
        }
        records.extend(
            existing
                .into_iter()
                .filter(|stored| ops::is_placeholder(&stored.remote))
                .map(|stored| MailboxRecord {
                    remote: stored.remote,
                    path: stored.mailbox.path,
                    role: stored.mailbox.role,
                    subscribed: stored.mailbox.subscribed,
                    selectable: stored.mailbox.selectable,
                    parent_remote: stored.parent_remote,
                }),
        );
        let replaced = storage.replace_mailboxes(account, &records)?;
        announce_removals(&storage, replaced.removed);
        let mut changed = replaced.changed;
        // Which folders belong to other users, and what the account may do
        // in them, as the server's listing says.
        let access: Vec<MailboxAccess> = folders
            .iter()
            .filter(|folder| folder.shared || folder.rights.is_some())
            .map(|folder| MailboxAccess {
                remote: folder.id.clone(),
                shared: folder.shared,
                rights: folder.rights,
            })
            .collect();
        changed |= storage.set_mailbox_access(account, &access)?;
        for stored in replaced.stored {
            let Some(folder) = by_remote.get(stored.remote.as_str()) else {
                continue;
            };
            let id = stored.mailbox.id;
            if stored.mailbox.color != folder.color
                && !queued
                    .iter()
                    .any(|(_, op)| matches!(op, Op::SetColor { mailbox, .. } if *mailbox == id))
            {
                changed |= storage.set_mailbox_color(id, folder.color.clone())?;
            }
            let optimistic = queued.iter().any(|(_, op)| match op {
                Op::Move { items, to, .. } => {
                    *to == id || items.iter().any(|item| item.mailbox == id)
                }
                Op::Copy { to, .. } => *to == id,
                Op::Delete { items } => items.iter().any(|item| item.mailbox == id),
                Op::Expunge { mailbox, .. }
                | Op::StoreExpunge { mailbox, .. }
                | Op::MarkRead { mailbox, .. }
                | Op::StoreMarkRead { mailbox, .. } => *mailbox == id,
                _ => false,
            });
            if !optimistic {
                changed |= storage.set_mailbox_counts(
                    id,
                    folder.total,
                    folder.unread.min(folder.total),
                )?;
            }
        }
        if changed {
            announce_mailboxes(&storage, account)?;
        }
        Ok(())
    }

    pub(super) fn sync_folder(&mut self, stored: StoredMailbox) -> Step {
        let mailbox = stored.mailbox.id;
        let limit = self.ctx.shared.options.sync_window.max(1);
        self.ctx.signals.mailbox_started(mailbox);
        // The first listing of a folder, and a rebuilt one, bring in mail
        // that is not news.
        let mut baseline = false;
        loop {
            if self.pause() {
                return Ok(ControlFlow::Break(()));
            }
            // The interlude can serve an older-mail request and advance the
            // checkpoint, even while paging through history.
            let Some(current) = self.ctx.lock()?.mailbox(mailbox)? else {
                return Ok(ControlFlow::Continue(()));
            };
            let reset = current
                .sync_state
                .as_deref()
                .and_then(|state| state.strip_prefix(RESET))
                .map(serde_json::from_str::<Reset>)
                .transpose()
                .map_err(StorageError::backend)?;
            let state = reset
                .as_ref()
                .map(|reset| reset.state.as_str())
                .or(current.sync_state.as_deref());
            let fresh = state.is_none();
            let response = self.driver.session.changes(&stored.remote, state, limit);
            let Some(delta) = self.accept(response)? else {
                return Ok(ControlFlow::Continue(()));
            };
            let page_error = self.driver.session.take_sync_error();
            if delta.more && !delta.reset && state == Some(delta.state.as_str()) {
                self.refusal.get_or_insert_with(|| {
                    RemoteError::new(
                        RemoteErrorKind::Protocol,
                        "the server did not advance the folder delta",
                    )
                });
                return Ok(ControlFlow::Continue(()));
            }
            let has_older = (fresh || delta.reset).then(|| {
                self.driver
                    .session
                    .checkpoint_has_older(Some(&delta.state))
                    .unwrap_or_else(|| {
                        stored.mailbox.total > limit
                            || (!delta.more
                                && u32::try_from(delta.upserted.len()).unwrap_or(u32::MAX) >= limit)
                    })
            });
            baseline |= fresh || delta.reset || reset.is_some();
            let mut storage = self.ctx.lock()?;
            if storage.mailbox(mailbox)?.is_none() {
                return Ok(ControlFlow::Continue(()));
            }
            let protected = Protected::of(&*storage, &stored)?;
            if protected.emptying {
                return Ok(ControlFlow::Continue(()));
            }
            let reset = if delta.reset {
                Some(Reset {
                    state: String::new(),
                    stale: storage
                        .refs_in(mailbox, 1..=Uid::MAX)?
                        .into_iter()
                        .filter(|item| !item.dirty && !protected.busy.contains(&item.id))
                        .map(|item| item.id)
                        .collect(),
                })
            } else {
                reset
            };
            // Keep treating an interrupted first listing as old mail after
            // reconnect, without marking any existing rows stale.
            let reset = reset.or_else(|| {
                (baseline && delta.more && page_error.is_some()).then(|| Reset {
                    state: String::new(),
                    stale: BTreeSet::new(),
                })
            });
            let more = delta.more;
            apply_delta(
                &mut storage,
                &stored,
                &protected,
                delta,
                reset,
                has_older,
                (!baseline).then_some((self.ctx.shared, self.ctx.signals)),
            )?;
            if let Some(error) = page_error {
                return Err(error.into());
            }
            if !more {
                return Ok(ControlFlow::Continue(()));
            }
        }
    }
}

fn folder_path(
    folder: &RemoteFolder,
    all: &HashMap<&str, &RemoteFolder>,
) -> Result<Vec<String>, Error> {
    let mut path = vec![folder.name.clone()];
    let mut seen = BTreeSet::from([folder.id.as_str()]);
    let mut next = folder.parent.as_deref();
    while let Some(parent) = next.and_then(|id| all.get(id)) {
        if !seen.insert(parent.id.as_str()) {
            return Err(protocol(format!(
                "cyclic parent chain of folder {}",
                folder.id
            )));
        }
        path.push(parent.name.clone());
        next = parent.parent.as_deref();
    }
    path.reverse();
    Ok(path)
}

/// Applies a delta of `stored`'s folder; `news`: the shared state when the
/// unread mail in it that is new here is news (the folder was synced
/// before), which, for an inbox, is screened for junk and noted for the
/// rules the engine runs itself, and, for a folder that announces its new
/// mail, announced.
fn apply_delta(
    storage: &mut Locked<'_>,
    stored: &StoredMailbox,
    protected: &Protected,
    delta: Delta,
    mut reset: Option<Reset>,
    has_older: Option<bool>,
    news: Option<(&Shared, &Signals)>,
) -> Result<(), Error> {
    let mailbox = stored.mailbox.id;
    let Stored {
        hits,
        changed: updated,
        fresh,
    } = store_items(storage, stored, protected, delta.upserted)?;
    let gone = if delta.removed.is_empty() {
        Vec::new()
    } else {
        storage.refs_by_remote(mailbox, &delta.removed)?
    };
    let mut removed: Vec<_> = gone
        .into_iter()
        .filter(|item| !protected.busy.contains(&item.id))
        .map(|item| item.id)
        .collect();
    if let Some(rebuilding) = &mut reset {
        for id in hits.into_iter().chain(removed.iter().copied()) {
            rebuilding.stale.remove(&id);
        }
        if !delta.more && !rebuilding.stale.is_empty() {
            removed.extend(
                storage
                    .refs_in(mailbox, 1..=Uid::MAX)?
                    .into_iter()
                    .filter(|item| {
                        rebuilding.stale.contains(&item.id)
                            && !item.dirty
                            && !protected.busy.contains(&item.id)
                    })
                    .map(|item| item.id),
            );
        }
    }
    if !removed.is_empty() {
        storage.delete_messages(&removed)?;
        announce_removals(storage, removed);
    }
    announce_upserts(storage, updated);
    let announces = notify::announces(&**storage, &stored.mailbox)?;
    let inbox = stored.mailbox.role == MailboxRole::Inbox;
    if let Some((shared, signals)) = news.filter(|_| inbox || announces) {
        let fresh = junk::screen(shared, storage, stored.mailbox.account, fresh);
        signals.note_arrivals(&fresh);
        if announces {
            storage.publish_new_mail(stored.mailbox.account, fresh);
        }
    }
    if let Some(has_older) = has_older {
        storage.set_mailbox_has_older(mailbox, has_older)?;
    }
    if let Some(mut rebuilding) = reset.filter(|_| delta.more) {
        rebuilding.state = delta.state;
        let encoded = serde_json::to_string(&rebuilding).map_err(StorageError::backend)?;
        storage.set_mailbox_sync_state(mailbox, Some(&format!("{RESET}{encoded}")))?;
    } else {
        storage.set_mailbox_sync_state(mailbox, Some(&delta.state))?;
    }
    Ok(())
}

/// What storing a page of items did.
#[derive(Default)]
pub(super) struct Stored {
    /// The stored messages the server listed, new or known.
    pub(super) hits: Vec<MessageId>,
    /// The summaries that actually changed, including those that changed
    /// thread.
    pub(super) changed: Vec<MessageSummary>,
    /// The unread messages stored for the first time.
    pub(super) fresh: Vec<MessageId>,
}

/// Stores new items and keeps local flag changes.
pub(super) fn store_items(
    storage: &mut Locked<'_>,
    stored: &StoredMailbox,
    protected: &Protected,
    mut items: Vec<RemoteItem>,
) -> Result<Stored, Error> {
    if items.is_empty() || protected.emptying {
        return Ok(Stored::default());
    }
    let mailbox = stored.mailbox.id;
    items.retain(|item| !protected.hidden.contains(&item.id));
    let remote: Vec<_> = items.iter().map(|item| item.id.clone()).collect();
    let known: HashMap<_, _> = storage
        .refs_by_remote(mailbox, &remote)?
        .into_iter()
        .filter_map(|entry| Some((entry.remote_id.clone()?, entry)))
        .collect();
    let mut hits = Vec::with_capacity(items.len());
    let mut statuses = Vec::new();
    let mut keywords = Vec::new();
    let mut focus = Vec::new();
    let mut attachments = Vec::new();
    let mut follow = Vec::new();
    let mut missing = Vec::new();
    for mut item in items {
        let Some(entry) = known.get(&item.id) else {
            missing.push(new_message(item));
            continue;
        };
        hits.push(entry.id);
        if entry.has_attachments.is_none()
            && let Some(has_files) = item.has_attachments
        {
            attachments.push((entry.id, has_files));
        }
        if entry.dirty || protected.busy.contains(&entry.id) {
            continue;
        }
        if entry.flags != item.flags {
            statuses.push((entry.id, item.flags));
        }
        item.keywords.sort_unstable();
        item.keywords.dedup();
        if entry.keywords != item.keywords {
            keywords.push((entry.id, item.keywords));
        }
        if item.focused.is_some() && entry.focused != item.focused {
            focus.push((entry.id, item.focused));
        }
        if entry.follow_up != item.follow_up {
            follow.push((entry.id, item.follow_up));
        }
    }
    let mut changed = BTreeSet::new();
    if !statuses.is_empty() {
        changed.extend(
            storage
                .set_flags(&statuses, false)?
                .into_iter()
                .map(|item| item.id),
        );
    }
    if !keywords.is_empty() {
        changed.extend(
            storage
                .set_keywords(&keywords, false)?
                .into_iter()
                .map(|item| item.id),
        );
    }
    if !focus.is_empty() {
        changed.extend(storage.set_focused(&focus)?.into_iter().map(|item| item.id));
    }
    if !attachments.is_empty() {
        changed.extend(storage.fill_attachment_flags(attachments)?);
    }
    if !follow.is_empty() {
        // A reply reminder keeps the follow-up date of its message.
        let ids: Vec<MessageId> = follow.iter().map(|(id, _)| *id).collect();
        let reminded = storage.reminded_messages(&ids)?;
        follow.retain(|(id, _)| !reminded.contains(id));
    }
    if !follow.is_empty() {
        changed.extend(
            storage
                .set_follow_ups(&follow)?
                .into_iter()
                .map(|item| item.id),
        );
    }
    let mut fresh = Vec::new();
    if !missing.is_empty() {
        let inserted = storage.insert_messages(mailbox, missing)?;
        fresh = unread(&inserted.added);
        hits.extend(inserted.added.iter().map(|item| item.id));
        changed.extend(
            inserted
                .added
                .into_iter()
                .chain(inserted.rethreaded)
                .map(|item| item.id),
        );
    }
    let changed: Vec<_> = changed.into_iter().collect();
    Ok(Stored {
        hits,
        changed: if changed.is_empty() {
            Vec::new()
        } else {
            storage.summaries(&changed)?
        },
        fresh,
    })
}

fn new_message(item: RemoteItem) -> NewMessage {
    NewMessage {
        remote_id: Some(item.id),
        subject: item.subject,
        from: item.from,
        to: item.to,
        cc: item.cc,
        date: item.date,
        flags: item.flags,
        keywords: item.keywords,
        has_attachments: item.has_attachments,
        preview: item.preview,
        focused: item.focused,
        priority: item.priority,
        unsubscribe_hint: item.unsubscribe_hint,
        list_id: item.list_id,
        follow_up: item.follow_up,
        size: item.size,
        links: ThreadLinks {
            message_id: item.message_id,
            in_reply_to: item.in_reply_to,
            references: item.references,
            server_thread: item.thread,
        },
        ..NewMessage::default()
    }
}
