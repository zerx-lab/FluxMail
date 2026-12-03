//! Taking back a message Graph holds for a deferred send.
//!
//! A draft with a deferred send time (`PidTagDeferredSendTime`) that is sent
//! waits in the Outbox folder until that time; Exchange then delivers it and
//! files the sent copy in Sent Items. Deleting it from the Outbox before
//! then cancels the send. A held message is named by its
//! `internetMessageId`: it is the one thing the message keeps whichever
//! folder it is in, and the engine knows it from the MIME it handed over.

use fluxmail_engine::{RemoteError, SubmissionStatus};
use ureq::http::Method;

use crate::http::{protocol, segment, value};
use crate::session::GraphSession;
use crate::wire::{Id, Page};

/// How long the engine lets Graph hold a message it may take back: Exchange
/// states no limit, and a longer wait is the engine's to keep on its device.
pub(crate) const MAX_DELAYED_SEND: u32 = 30 * 86_400;

impl GraphSession {
    /// The id of the message in the folder known as `folder` (`outbox`,
    /// `sentitems`) whose `internetMessageId` is `message_id`.
    fn find_by_message_id(
        &self,
        folder: &str,
        message_id: &str,
    ) -> Result<Option<String>, RemoteError> {
        let filter = format!("internetMessageId eq '{}'", message_id.replace('\'', "''"));
        let target = self.http.under(&format!(
            "/mailFolders/{}/messages?$filter={}&$select=id",
            segment(folder),
            value(&filter)
        ));
        let page: Page<Id> = self.http.get(&target, None)?.ok()?.json()?;
        Ok(page.value.into_iter().next().map(|message| message.id))
    }

    /// Where the message is: still in the Outbox is pending; in Sent Items it
    /// went out; in neither it was taken back (or removed by its owner).
    pub(crate) fn submission_status(
        &self,
        message_id: &str,
    ) -> Result<SubmissionStatus, RemoteError> {
        // The Outbox first: a message that moves between the two lookups is
        // then found by the second one.
        if self.find_by_message_id("outbox", message_id)?.is_some() {
            return Ok(SubmissionStatus::Pending);
        }
        if self.find_by_message_id("sentitems", message_id)?.is_some() {
            return Ok(SubmissionStatus::Final);
        }
        Ok(SubmissionStatus::Canceled)
    }

    /// Deletes the message from the Outbox for good (a plain delete would
    /// keep a copy in Deleted Items). A message no longer in the Outbox is
    /// on its way or gone: it cannot be taken back.
    pub(crate) fn cancel_submission(&self, message_id: &str) -> Result<(), RemoteError> {
        let Some(id) = self.find_by_message_id("outbox", message_id)? else {
            return Err(protocol("cannotUnsend"));
        };
        let target = self
            .http
            .under(&format!("/messages/{}/permanentDelete", segment(&id)));
        let reply = self.http.send_empty(Method::POST, &target)?;
        // Taken out by someone else between the lookup and now: as good as
        // canceled.
        if reply.status == 404 {
            return Ok(());
        }
        reply.ok().map(drop)
    }
}
