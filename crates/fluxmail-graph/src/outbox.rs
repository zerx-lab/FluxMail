//! Taking back a message Graph holds for a deferred send.
//!
//! A draft with a deferred send time (`PidTagDeferredSendTime`) that is sent
//! waits in the Outbox folder until that time; Exchange then delivers it and
//! files the sent copy in Sent Items. Deleting it before then cancels the
//! send. Graph takes a send before Exchange acts on it, so for a while the
//! message can still be a draft. A held message is named by its
//! `internetMessageId`: it is the one thing the message keeps whichever
//! folder it is in, and the engine knows it from the MIME it handed over.
//!
//! Several messages can carry that name: an attempt to send whose outcome
//! was in doubt can leave its draft behind, and the next one makes another.
//! So such a draft says the least about what became of the message, and
//! taking the message back takes all of them.

use fluxmail_engine::{RemoteError, RemoteErrorKind, SubmissionStatus};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::batch::Call;
use crate::http::{Reply, protocol, segment, value};
use crate::session::GraphSession;
use crate::wire::{Id, Page, or_default};
use crate::write::PROP_DEFERRED_SEND;

/// How long the engine lets Graph hold a message it may take back: Exchange
/// states no limit, and a longer wait is the engine's to keep on its device.
pub(crate) const MAX_DELAYED_SEND: u32 = 30 * 86_400;

/// A message as the lookup of a held one reads it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Found {
    id: String,
    is_draft: bool,
    /// The deferred send time alone, on a message that has one.
    #[serde(default, deserialize_with = "or_default")]
    single_value_extended_properties: Vec<serde::de::IgnoredAny>,
}

/// The messages that carry the name of a held one.
struct Whereabouts {
    /// The ids of those in the Outbox.
    outbox: Vec<String>,
    /// The ids of the drafts with a deferred send time: Exchange has not got
    /// to them yet, or an earlier attempt left them behind.
    drafts: Vec<String>,
    /// Whether there is a sent copy, in whichever folder.
    sent: bool,
}

impl Whereabouts {
    /// The ids of all that are not sent.
    fn into_held(self) -> Vec<String> {
        let mut held = self.outbox;
        held.extend(self.drafts);
        held
    }
}

/// The `$filter` for the messages whose `internetMessageId` is `message_id`,
/// encoded for a query.
pub(crate) fn named(message_id: &str) -> String {
    value(&format!(
        "internetMessageId eq '{}'",
        message_id.replace('\'', "''")
    ))
}

impl GraphSession {
    /// Looks for the messages whose `internetMessageId` is `message_id`. One
    /// goes from draft to Outbox to wherever the sent copy is filed: the
    /// Outbox is read last, so that one that gets there meanwhile is not
    /// taken for sent.
    fn locate(&self, message_id: &str) -> Result<Whereabouts, RemoteError> {
        let filter = named(message_id);
        let expand = value(&format!(
            "singleValueExtendedProperties($filter=id eq '{PROP_DEFERRED_SEND}')"
        ));
        let target = self.http.under(&format!(
            "/messages?$filter={filter}&$select=id,isDraft&$expand={expand}"
        ));
        let anywhere: Vec<Found> = self.listed(&target)?;
        let target = self.http.under(&format!(
            "/mailFolders/outbox/messages?$filter={filter}&$select=id"
        ));
        let outbox: Vec<String> = self
            .listed::<Id>(&target)?
            .into_iter()
            .map(|message| message.id)
            .collect();

        let mut drafts = Vec::new();
        let mut sent = false;
        for message in anywhere {
            if outbox.contains(&message.id) {
                continue;
            }
            if !message.is_draft {
                sent = true;
            } else if !message.single_value_extended_properties.is_empty() {
                // A draft without a send time is one the person saved.
                drafts.push(message.id);
            }
        }
        Ok(Whereabouts {
            outbox,
            drafts,
            sent,
        })
    }

    /// Everything the listing at `target` holds, all its pages.
    pub(crate) fn listed<T: DeserializeOwned>(&self, target: &str) -> Result<Vec<T>, RemoteError> {
        self.listed_from(self.http.get(target, None)?.ok()?)
    }

    /// Everything the listing that `reply` is the first page of holds.
    pub(crate) fn listed_from<T: DeserializeOwned>(
        &self,
        mut reply: Reply,
    ) -> Result<Vec<T>, RemoteError> {
        let mut items = Vec::new();
        loop {
            let Page { value, next, .. } = reply.json::<Page<T>>()?;
            items.extend(value);
            match next {
                Some(link) => reply = self.http.follow(&link, None)?.ok()?,
                None => return Ok(items),
            }
        }
    }

    /// Deletes what earlier attempts to send the message left unsent, so
    /// that the next one is the only one.
    pub(crate) fn clear_held(&self, message_id: &str) -> Result<(), RemoteError> {
        self.destroy(&self.locate(message_id)?.into_held())
    }

    /// Never says that the message was taken back: one that is nowhere may
    /// as well have been sent and its copy removed, or not kept.
    pub(crate) fn submission_status(
        &self,
        message_id: &str,
    ) -> Result<SubmissionStatus, RemoteError> {
        let found = self.locate(message_id)?;
        Ok(if !found.outbox.is_empty() {
            SubmissionStatus::Pending
        } else if found.sent {
            SubmissionStatus::Final
        } else if !found.drafts.is_empty() {
            SubmissionStatus::Pending
        } else {
            SubmissionStatus::Unknown
        })
    }

    /// Deletes every message held under the name for good (a plain delete
    /// would keep a copy in Deleted Items), and looks again. With a sent
    /// copy the message cannot be taken back. Without one, a message that
    /// was gone before it was deleted leaves open what became of it: that is
    /// [`RemoteErrorKind::Unreachable`], and the status tells later.
    pub(crate) fn cancel_submission(&self, message_id: &str) -> Result<(), RemoteError> {
        let held = self.locate(message_id)?.into_held();
        let calls: Vec<Call> = held
            .iter()
            .map(|id| {
                let target = format!("/messages/{}/permanentDelete", segment(id));
                Call::post(self.http.under(&target), None).idempotent()
            })
            .collect();
        let mut taken = !calls.is_empty();
        for answer in self.http.batch(&calls)? {
            if answer.status == 404 {
                taken = false;
            } else {
                answer.ok()?;
            }
        }

        let left = self.locate(message_id)?;
        if left.sent {
            return Err(protocol("cannotUnsend"));
        }
        if !taken || !left.into_held().is_empty() {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "Graph did not confirm that the message was taken back",
            ));
        }
        Ok(())
    }
}
