//! What accounts remember of calendar events (`invitations`).

use fluxmail_engine::{InvitationProof, InvitationRecord, StorageError};
use fluxmail_proto::{AccountId, InvitationResponse};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::convert::{Unrecognized, decode, encode};
use crate::db::{column, exec, query, write};

fn response_text(response: InvitationResponse) -> &'static str {
    match response {
        InvitationResponse::Accepted => "accepted",
        InvitationResponse::Tentative => "tentative",
        InvitationResponse::Declined => "declined",
    }
}

fn response_from_text(text: &str) -> Result<InvitationResponse, StorageError> {
    match text {
        "accepted" => Ok(InvitationResponse::Accepted),
        "tentative" => Ok(InvitationResponse::Tentative),
        "declined" => Ok(InvitationResponse::Declined),
        value => Err(StorageError::backend(Unrecognized {
            what: "invitation response",
            value: value.to_owned(),
        })),
    }
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    account: AccountId,
    uid: &str,
    instance: &str,
) -> Result<Option<InvitationRecord>, StorageError> {
    let rows = query(
        db,
        "SELECT sequence, cancelled, organizer, sent_by, sender, stamp, response, attendees
         FROM invitations
         WHERE account_id = ? AND parking = 0 AND uid = ? AND instance = ?",
        vec![account.get().into(), uid.into(), instance.into()],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let sequence: i64 = column(row, "sequence")?;
    let cancelled: i64 = column(row, "cancelled")?;
    let organizer: Option<String> = column(row, "organizer")?;
    let response: Option<String> = column(row, "response")?;
    let attendees: String = column(row, "attendees")?;
    Ok(Some(InvitationRecord {
        account,
        uid: uid.to_owned(),
        instance: instance.to_owned(),
        sequence: u32::try_from(sequence).map_err(StorageError::backend)?,
        cancelled: cancelled != 0,
        organizer,
        sent_by: column(row, "sent_by")?,
        sender: column(row, "sender")?,
        stamp: column(row, "stamp")?,
        response: response.as_deref().map(response_from_text).transpose()?,
        attendees: decode(&attendees)?,
    }))
}

pub(crate) fn put(
    db: &DatabaseConnection,
    record: &InvitationRecord,
) -> Result<bool, StorageError> {
    let attendees = encode(&record.attendees)?;
    let response = record.response.map(response_text);
    write(db, |txn| {
        let held = query(
            txn,
            "SELECT 1 AS held FROM accounts WHERE id = ?",
            vec![record.account.get().into()],
        )?;
        if held.is_empty() {
            return Ok(false);
        }
        exec(
            txn,
            "INSERT INTO invitations
                 (account_id, uid, instance, sequence, cancelled, organizer, sent_by, sender,
                  stamp, response, attendees)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (account_id, parking, uid, instance) DO UPDATE SET
                 sequence = excluded.sequence, cancelled = excluded.cancelled,
                 organizer = excluded.organizer, sent_by = excluded.sent_by,
                 sender = excluded.sender, stamp = excluded.stamp,
                 response = excluded.response,
                 attendees = excluded.attendees,
                 organizer_proof = CASE
                     WHEN excluded.cancelled = 0
                     AND invitations.sequence = excluded.sequence
                     AND invitations.stamp IS excluded.stamp
                     AND invitations.organizer IS excluded.organizer
                     THEN invitations.organizer_proof END",
            vec![
                record.account.get().into(),
                record.uid.as_str().into(),
                record.instance.as_str().into(),
                i64::from(record.sequence).into(),
                i64::from(record.cancelled).into(),
                record.organizer.clone().into(),
                record.sent_by.clone().into(),
                record.sender.clone().into(),
                record.stamp.into(),
                response.map(str::to_owned).into(),
                attendees.as_str().into(),
            ],
        )?;
        Ok(true)
    })
}

pub(crate) fn proof(
    db: &impl ConnectionTrait,
    account: AccountId,
    uid: &str,
    instance: &str,
) -> Result<Option<InvitationProof>, StorageError> {
    let rows = query(
        db,
        "SELECT organizer_proof FROM invitations
         WHERE account_id = ? AND parking = 0 AND uid = ? AND instance = ? AND organizer_proof IS NOT NULL",
        vec![account.get().into(), uid.into(), instance.into()],
    )?;
    rows.first()
        .map(|row| {
            let encoded: String = column(row, "organizer_proof")?;
            decode(&encoded)
        })
        .transpose()
}

pub(crate) fn forget_proof(
    db: &impl ConnectionTrait,
    account: AccountId,
    uid: &str,
) -> Result<(), StorageError> {
    exec(
        db,
        "UPDATE invitations SET organizer_proof = NULL
         WHERE account_id = ? AND parking = 0 AND uid = ? AND instance = ''",
        vec![account.get().into(), uid.into()],
    )?;
    Ok(())
}

pub(crate) fn confirm(
    db: &DatabaseConnection,
    record: &InvitationRecord,
    proof: InvitationProof,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        if record.cancelled
            || get(txn, record.account, &record.uid, &record.instance)?.as_ref() != Some(record)
        {
            return Ok(false);
        }
        Ok(exec(
            txn,
            "UPDATE invitations SET organizer_proof = ?
             WHERE account_id = ? AND parking = 0 AND uid = ? AND instance = ?",
            vec![
                encode(&proof)?.into(),
                record.account.get().into(),
                record.uid.as_str().into(),
                record.instance.as_str().into(),
            ],
        )? == 1)
    })
}
