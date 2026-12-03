//! Which folders announce their new mail, and the senders that are marked
//! (the new mail settings of the [`Storage`](fluxmail_engine::Storage)
//! impl).

use fluxmail_engine::StorageError;
use fluxmail_proto::MailboxId;
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::db::{column, exec, query, write};

pub(crate) fn mailbox_notifications(
    db: &impl ConnectionTrait,
) -> Result<Vec<(MailboxId, bool)>, StorageError> {
    query(
        db,
        "SELECT mailbox_id, notify FROM mailbox_notifications ORDER BY mailbox_id",
        Vec::new(),
    )?
    .iter()
    .map(|row| {
        let mailbox: i64 = column(row, "mailbox_id")?;
        let notify: bool = column(row, "notify")?;
        Ok((MailboxId::new(mailbox), notify))
    })
    .collect()
}

pub(crate) fn set_mailbox_notification(
    db: &DatabaseConnection,
    mailbox: MailboxId,
    notify: Option<bool>,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let exists = query(
            txn,
            "SELECT 1 AS found FROM mailboxes WHERE id = ?",
            vec![mailbox.get().into()],
        )?;
        if exists.is_empty() {
            return Ok(false);
        }
        match notify {
            Some(notify) => exec(
                txn,
                "INSERT INTO mailbox_notifications (mailbox_id, notify) VALUES (?, ?)
                 ON CONFLICT (mailbox_id) DO UPDATE SET notify = excluded.notify
                 WHERE notify != excluded.notify",
                vec![mailbox.get().into(), i64::from(notify).into()],
            )?,
            None => exec(
                txn,
                "DELETE FROM mailbox_notifications WHERE mailbox_id = ?",
                vec![mailbox.get().into()],
            )?,
        };
        Ok(true)
    })
}

pub(crate) fn vip_senders(db: &impl ConnectionTrait) -> Result<Vec<String>, StorageError> {
    query(
        db,
        "SELECT address FROM vip_senders ORDER BY address",
        Vec::new(),
    )?
    .iter()
    .map(|row| column(row, "address"))
    .collect()
}

pub(crate) fn set_vip_senders(
    db: &DatabaseConnection,
    addresses: &[String],
) -> Result<(), StorageError> {
    write(db, |txn| {
        exec(txn, "DELETE FROM vip_senders", Vec::new())?;
        for address in addresses {
            exec(
                txn,
                "INSERT INTO vip_senders (address) VALUES (?) ON CONFLICT (address) DO NOTHING",
                vec![address.clone().into()],
            )?;
        }
        Ok(())
    })
}
