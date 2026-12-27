//! Editor and retention resources outlive the panel which requested them.
//! The store receives every successful reply, even if the panel disappeared
//! while the native backend was working. Dropping an undelivered lease is
//! therefore the same operation as closing its last live editor.
use std::rc::Rc;

use fluxmail_proto::{
    AttachmentContent, AttachmentRef, Bytes, Command, MessageId, PartId, Query, Response,
    StagedProbe,
};

use super::{Message, Store};

#[derive(Clone)]
pub(crate) struct StagedFile(Rc<StagedCopy>);

struct StagedCopy {
    store: Store,
    token: String,
    size: u64,
    source: Option<AttachmentRef>,
    probe: Option<StagedProbe>,
}

/// Own the release guard from Begin, but expose no readable content until
/// Finish succeeds. Cancellation at either await drops that same guard.
pub(crate) struct PendingStage(StagedCopy);

impl PendingStage {
    pub(crate) async fn append(&mut self, offset: u64, bytes: Vec<u8>) -> Result<(), Message> {
        match self
            .0
            .store
            .request(Query::AppendAttachmentStage {
                token: self.0.token.clone(),
                offset,
                bytes: Bytes(bytes),
            })
            .await?
        {
            Response::AppendAttachmentStage => Ok(()),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn finish(mut self) -> Result<StagedFile, Message> {
        let Response::FinishAttachmentStage(probe) = self
            .0
            .store
            .request(Query::FinishAttachmentStage {
                token: self.0.token.clone(),
            })
            .await?
        else {
            return Err(Message::MailOperation);
        };
        if probe.size != self.0.size {
            return Err(Message::MailOperation);
        }
        self.0.probe = Some(probe);
        Ok(StagedFile(Rc::new(self.0)))
    }
}

impl PartialEq for StagedFile {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for StagedFile {}

impl StagedFile {
    pub(crate) fn matches_token(&self, token: &str) -> bool {
        self.0.token == token
    }

    pub(crate) fn probe(&self) -> Option<&StagedProbe> {
        self.0.probe.as_ref()
    }

    pub(crate) fn content(&self) -> AttachmentContent {
        self.content_from(None)
    }

    /// The content, named as a copy of that stored message or part of it.
    pub(crate) fn content_from(
        &self,
        copied_from: Option<(MessageId, Option<PartId>)>,
    ) -> AttachmentContent {
        AttachmentContent::Staged {
            token: self.0.token.clone(),
            size: self.0.size,
            source: self.0.source.clone(),
            expected_sender: None,
            copied_from,
        }
    }
}

impl Drop for StagedCopy {
    fn drop(&mut self) {
        self.store
            .release_attachment_resource(Command::ReleaseStagedAttachment {
                token: std::mem::take(&mut self.token),
            });
    }
}

pub(crate) struct RetentionLease {
    store: Store,
    operation: u64,
    finished: bool,
}

impl RetentionLease {
    pub(crate) fn operation(&self) -> u64 {
        self.operation
    }

    /// A definitive reply has already consumed this engine operation.
    pub(crate) fn finish(mut self) {
        self.finished = true;
    }
}

impl Drop for RetentionLease {
    fn drop(&mut self) {
        if !self.finished {
            self.store
                .release_attachment_resource(Command::CancelAttachmentRetention {
                    operation: self.operation,
                });
        }
    }
}

impl Store {
    fn release_attachment_resource(self, command: Command) {
        // Engine teardown itself disposes all outstanding session resources.
        if self.owner.is_live() {
            self.run_operation(async move {
                if self.send_raw(command).await.is_err() {
                    log::warn!("could not release an attachment session resource");
                }
            });
        }
    }

    async fn acquire_attachment_resource<T: 'static>(
        self,
        query: Query,
        lease: impl FnOnce(Response) -> Option<T> + 'static,
    ) -> Result<T, Message> {
        let (tx, rx) = async_channel::bounded(1);
        self.run_operation(async move {
            if !tx.is_closed() {
                let resource = self.query_raw(query).await.ok().and_then(lease);
                // A closed receiver leaves the lease in the send error.
                drop(tx.try_send(resource));
            }
        });
        rx.recv().await.ok().flatten().ok_or(Message::MailOperation)
    }

    pub(crate) async fn stage_attachment(
        self,
        bytes: Vec<u8>,
        source: Option<AttachmentRef>,
    ) -> Result<StagedFile, Message> {
        let size = u64::try_from(bytes.len()).map_err(|_| Message::MailOperation)?;
        self.acquire_attachment_resource(
            Query::StageAttachment {
                bytes: Bytes(bytes),
            },
            move |reply| {
                let Response::StageAttachment(token) = reply else {
                    return None;
                };
                Some(StagedFile(Rc::new(StagedCopy {
                    store: self,
                    token,
                    size,
                    source,
                    probe: None,
                })))
            },
        )
        .await
    }

    /// The bytes of a file attached to a message being written.
    pub(crate) async fn draft_file(self, content: AttachmentContent) -> Result<Vec<u8>, Message> {
        let query = match content {
            AttachmentContent::Bytes(bytes) => return Ok(bytes.0),
            AttachmentContent::Part { message, part } => {
                return self.attachment(message, part, None, None).await;
            }
            AttachmentContent::Staged { token, .. } => Query::StagedAttachment { token },
            AttachmentContent::Message(id) => Query::ForwardedMessage { id },
        };
        match self.request(query).await? {
            Response::StagedAttachment(bytes) | Response::ForwardedMessage(bytes) => Ok(bytes.0),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn begin_attachment_stage(self, size: u64) -> Result<PendingStage, Message> {
        self.acquire_attachment_resource(Query::BeginAttachmentStage { size }, move |reply| {
            let Response::BeginAttachmentStage(token) = reply else {
                return None;
            };
            Some(PendingStage(StagedCopy {
                store: self,
                token,
                size,
                source: None,
                probe: None,
            }))
        })
        .await
    }

    pub(crate) async fn begin_retention(self) -> Result<RetentionLease, Message> {
        self.acquire_attachment_resource(Query::BeginAttachmentRetention, move |reply| {
            let Response::BeginAttachmentRetention(operation) = reply else {
                return None;
            };
            Some(RetentionLease {
                store: self,
                operation,
                finished: false,
            })
        })
        .await
    }
}
