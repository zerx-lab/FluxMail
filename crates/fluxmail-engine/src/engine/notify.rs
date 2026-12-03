//! Which new mail is announced: the folders that announce theirs
//! ([`Event::NewMail`]) and the senders whose mail is marked as VIP.
//!
//! An inbox announces its new mail unless the person said it should not; any
//! other folder announces its new mail only when the person said it should.
//! That is how mail a rule files in another folder is announced where it
//! lands: a server's own rules deliver it there, and the engine's local rules
//! file it there (see [`announce_filed`]).

use fluxmail_proto::{
    EmailAddress, Event, Mailbox, MailboxId, MailboxNotify, MailboxRole, NewMailSettings,
};

use super::Engine;
use crate::{Error, Storage};
#[cfg(test)]
mod tests;

impl Engine {
    pub(super) fn new_mail_settings(&self) -> Result<NewMailSettings, Error> {
        settings(&*self.shared.lock()?)
    }

    /// Keeps the folder's decision (`None` removes it) and tells the
    /// subscribers when that changed the settings.
    pub(super) fn set_mailbox_notify(
        &self,
        mailbox: MailboxId,
        notify: Option<bool>,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let before = settings(&*storage)?;
        if !storage.set_mailbox_notification(mailbox, notify)? {
            return Err(Error::MailboxNotFound(mailbox));
        }
        announce_if_changed(&mut storage, &before)
    }

    /// Replaces the VIP list with `addresses`, lowercase and without
    /// repeats, and tells the subscribers when that changed the settings.
    pub(super) fn set_vip_senders(&self, addresses: Vec<EmailAddress>) -> Result<(), Error> {
        let mut list: Vec<String> = addresses
            .iter()
            .map(|address| address.as_str().to_lowercase())
            .collect();
        list.sort();
        list.dedup();
        let mut storage = self.shared.lock()?;
        let before = settings(&*storage)?;
        storage.set_vip_senders(&list)?;
        announce_if_changed(&mut storage, &before)
    }
}

/// The settings as the protocol shows them.
pub(crate) fn settings(storage: &dyn Storage) -> Result<NewMailSettings, Error> {
    Ok(NewMailSettings {
        folders: storage
            .mailbox_notifications()?
            .into_iter()
            .map(|(mailbox, notify)| MailboxNotify { mailbox, notify })
            .collect(),
        vip: storage
            .vip_senders()?
            .iter()
            .filter_map(|address| EmailAddress::parse(address).ok())
            .collect(),
    })
}

fn announce_if_changed(
    storage: &mut crate::shared::Locked<'_>,
    before: &NewMailSettings,
) -> Result<(), Error> {
    let now = settings(&**storage)?;
    if now != *before {
        storage.publish(Event::NewMailSettingsChanged(now));
    }
    Ok(())
}

/// Whether new mail in `mailbox` is announced: what the person decided for
/// the folder, else whether it is an inbox.
pub(crate) fn announces(storage: &dyn Storage, mailbox: &Mailbox) -> Result<bool, Error> {
    let decided = storage
        .mailbox_notifications()?
        .into_iter()
        .find_map(|(id, notify)| (id == mailbox.id).then_some(notify));
    Ok(decided.unwrap_or(mailbox.role == MailboxRole::Inbox))
}

/// Whether the mailbox with `id` announces its new mail; `false` for one
/// that is gone.
pub(crate) fn announces_id(storage: &dyn Storage, id: MailboxId) -> Result<bool, Error> {
    match storage.mailbox(id)? {
        Some(stored) => announces(storage, &stored.mailbox),
        None => Ok(false),
    }
}

/// The messages among `arrived_in` that a rule filed in a folder that
/// announces its new mail while their arrival folder did not (the arrival
/// was announced only when it did): announced now, where they are.
/// `arrived_in` holds each message the rules ran for and the folder it
/// landed in.
pub(crate) fn announce_filed(
    storage: &mut crate::shared::Locked<'_>,
    account: fluxmail_proto::AccountId,
    arrived_in: &[(fluxmail_proto::MessageId, MailboxId)],
) -> Result<(), Error> {
    let ids: Vec<_> = arrived_in.iter().map(|(id, _)| *id).collect();
    let mut filed = Vec::new();
    for summary in storage.summaries(&ids)? {
        let Some(&(_, origin)) = arrived_in.iter().find(|(id, _)| *id == summary.id) else {
            continue;
        };
        if summary.mailbox == origin || summary.flags.seen {
            continue;
        }
        if announces_id(&**storage, summary.mailbox)? && !announces_id(&**storage, origin)? {
            filed.push(summary.id);
        }
    }
    storage.publish_new_mail(account, filed);
    Ok(())
}
