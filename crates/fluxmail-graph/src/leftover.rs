//! Importing a message, and going on with an import that was interrupted.
//!
//! A message is stored in steps: Graph creates it, dated now, then takes its
//! attachments when it is large, then its flags and at last its date. When
//! the connection is lost or the app ends between two, a message is left
//! behind that is not the whole import yet.
//!
//! The engine is told the id as soon as Graph gives it, and hands it back to
//! have the import finished. Only when the answer to the first step was lost
//! is there no id. The message is then looked for by its `Message-ID`: a
//! draft that has the import's date is complete, since that is set last, and
//! one without it is finished by the [`GraphSession::import`] that follows,
//! which has the message at hand to finish it from.
//!
//! The person can have a message with the same `Message-ID` in the folder.
//! One that was received or sent is not a draft, as every upload is and
//! stays (Exchange clears `mfUnsent` on a submission only), so it is never
//! taken for the import. A draft of theirs is, when it is the newest and
//! either has the attachments of the import, or has none and was not changed
//! since it was created: it takes the import's flags and date. A message
//! that was only looked for is never deleted.

use fluxmail_engine::RemoteError;
use fluxmail_proto::MessageFlags;
use mail_parser::{Message, MessageParser, MessagePart};
use serde::Deserialize;

use crate::batch::Call;
use crate::http::{protocol, segment, value};
use crate::large::{MIME_LIMIT, file_name, is_protected};
use crate::outbox::named;
use crate::session::GraphSession;
use crate::stamp;
use crate::write::{held_name, stored_fields};

/// How long after its creation, in seconds, Exchange may still be at work on
/// a message nobody changed.
const SETTLING: i64 = 60;

/// How many bytes more than its file Graph may count an attachment as: its
/// size takes in the properties Exchange keeps with it.
const ATTACHMENT_OVERHEAD: usize = 4096;

const DRAFT_SELECT: &str =
    "id,isDraft,parentFolderId,receivedDateTime,createdDateTime,lastModifiedDateTime";

/// A message that is or may be an import.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Draft {
    id: String,
    is_draft: bool,
    parent_folder_id: Option<String>,
    received_date_time: Option<String>,
    created_date_time: Option<String>,
    last_modified_date_time: Option<String>,
}

impl Draft {
    fn received(&self) -> Option<i64> {
        self.received_date_time.as_deref().and_then(stamp::parse)
    }

    fn created(&self) -> Option<i64> {
        self.created_date_time.as_deref().and_then(stamp::parse)
    }

    fn is_untouched(&self) -> bool {
        let modified = self
            .last_modified_date_time
            .as_deref()
            .and_then(stamp::parse);
        self.created()
            .zip(modified)
            .is_some_and(|(created, modified)| modified.saturating_sub(created) <= SETTLING)
    }
}

/// What may be left of an interrupted import.
pub(crate) struct Leftover {
    folder: String,
    /// The `Message-ID`, in angle brackets.
    name: String,
    draft: Draft,
}

impl Leftover {
    fn is_of(&self, folder: &str, raw: &[u8]) -> bool {
        self.folder == folder && held_name(raw).as_deref() == Some(self.name.as_str())
    }
}

#[derive(Deserialize)]
struct Attached {
    name: Option<String>,
    size: Option<usize>,
}

impl Attached {
    fn is(&self, part: &MessagePart<'_>) -> bool {
        let length = part.decoded().len();
        self.name.as_deref() == Some(file_name(part))
            && self.size.is_some_and(|size| {
                (length..=length.saturating_add(ATTACHMENT_OVERHEAD)).contains(&size)
            })
    }
}

impl GraphSession {
    /// Stores `raw` as [`append`](Self::append) does, and tells `created` the
    /// id of the message as soon as there is one. What
    /// [`find_message`](Self::find_message) found of an interrupted import of
    /// the same message is finished instead.
    pub(crate) fn import(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: i64,
        created: &mut dyn FnMut(&str),
    ) -> Result<String, RemoteError> {
        if let Some(leftover) = self
            .leftover
            .take()
            .filter(|leftover| leftover.is_of(folder, raw))
            && let Some(missing) = self.missing(&leftover.draft, raw, false)?
        {
            let id = leftover.draft.id;
            created(&id);
            if self.complete_import(&id, raw, missing, flags, received)? {
                return Ok(id);
            }
        }
        self.store(folder, raw, flags, Some(received), created)
    }

    /// Finishes the import of `raw` to `folder` that `created` was told the
    /// `id` of; `false` when it is not there any more. One that cannot be
    /// finished is deleted, as [`append`](Self::append) does.
    pub(crate) fn finish_import(
        &self,
        folder: &str,
        id: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: i64,
    ) -> Result<bool, RemoteError> {
        let reply = self.http.get(
            &self.http.under(&format!(
                "/messages/{}?$select={}",
                segment(id),
                value(DRAFT_SELECT)
            )),
            None,
        )?;
        if reply.status == 404 {
            return Ok(false);
        }
        let draft: Draft = reply.ok()?.json()?;
        if draft.parent_folder_id.as_deref() != Some(folder) {
            return Ok(false);
        }
        if draft.received() == Some(received) {
            return Ok(true);
        }
        let Some(missing) = self.missing(&draft, raw, true)? else {
            return Ok(false);
        };
        self.complete_import(id, raw, missing, flags, received)
            .map_err(|error| self.discard(id, error))
    }

    /// The import of `message_id` (without angle brackets) dated `received`
    /// that `folder` holds, when it is complete. An incomplete one is kept in
    /// mind for the [`import`](Self::import) that follows.
    pub(crate) fn find_message(
        &mut self,
        folder: &str,
        message_id: &str,
        received: i64,
    ) -> Result<Option<String>, RemoteError> {
        self.leftover = None;
        let name = format!("<{message_id}>");
        let mut drafts: Vec<Draft> = self.listed(&self.http.under(&format!(
            "/mailFolders/{}/messages?$filter={}&$select={}",
            segment(folder),
            named(&name),
            value(DRAFT_SELECT),
        )))?;
        drafts.retain(|message| message.is_draft);
        if let Some(at) = drafts
            .iter()
            .position(|draft| draft.received() == Some(received))
        {
            return Ok(Some(drafts.swap_remove(at).id));
        }
        // An upload is newer than whatever was there to be imported beside.
        self.leftover = drafts
            .into_iter()
            .max_by_key(Draft::created)
            .map(|draft| Leftover {
                folder: folder.to_owned(),
                name,
                draft,
            });
        Ok(None)
    }

    /// Adds to the message `id` those attachments of `raw` whose places are
    /// in `missing`, then its flags and date; `false` when it is gone.
    fn complete_import(
        &self,
        id: &str,
        raw: &[u8],
        missing: Vec<usize>,
        flags: MessageFlags,
        received: i64,
    ) -> Result<bool, RemoteError> {
        if !missing.is_empty() {
            let message = parse(raw)?;
            let parts: Vec<MessagePart<'_>> = message
                .attachments()
                .enumerate()
                .filter(|(place, _)| missing.contains(place))
                .map(|(_, part)| part)
                .collect();
            self.attach_all(id, &parts)?;
        }
        // In one request, so that the date never tells of a completeness
        // that is not there.
        let target = self.http.under(&format!("/messages/{}", segment(id)));
        let answer = self
            .http
            .batch(&[Call::patch(target, stored_fields(flags, received))])?
            .into_iter()
            .next()
            .ok_or_else(|| protocol("Graph left a batch request unanswered"))?;
        if answer.status == 404 {
            return Ok(false);
        }
        answer.ok()?;
        Ok(true)
    }

    /// The places, among the attachments of `raw`, of those `draft` still
    /// lacks. `None` when the draft is gone, or not known to be the import
    /// (`claimed`) and not like one either.
    fn missing(
        &self,
        draft: &Draft,
        raw: &[u8],
        claimed: bool,
    ) -> Result<Option<Vec<usize>>, RemoteError> {
        // Such a message was created whole.
        if raw.len() <= MIME_LIMIT {
            return Ok((claimed || draft.is_untouched()).then(Vec::new));
        }
        let message = parse(raw)?;
        if is_protected(&message) {
            return Ok(None);
        }
        let reply = self.http.get(
            &self.http.under(&format!(
                "/messages/{}/attachments?$select=id,name,size",
                segment(&draft.id)
            )),
            None,
        )?;
        if reply.status == 404 {
            return Ok(None);
        }
        let mut held: Vec<Attached> = self.listed_from(reply.ok()?)?;
        if claimed {
            // They are uploaded in order: it has the first few.
            return Ok(Some((held.len()..message.attachments().count()).collect()));
        }
        let empty = held.is_empty();
        let mut missing = Vec::new();
        for (place, part) in message.attachments().enumerate() {
            match held.iter().position(|attached| attached.is(&part)) {
                Some(at) => drop(held.swap_remove(at)),
                None => missing.push(place),
            }
        }
        // Attachments tell the import, all of them being its own; that they
        // were added changed the draft, so its times then tell nothing.
        let alike = if empty {
            draft.is_untouched()
        } else {
            held.is_empty()
        };
        Ok(alike.then_some(missing))
    }
}

fn parse(raw: &[u8]) -> Result<Message<'_>, RemoteError> {
    MessageParser::default()
        .parse(raw)
        .ok_or_else(|| protocol("the imported message cannot be read"))
}
