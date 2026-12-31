//! Writing: flags, moves, deletions, folders, storing and sending.

use std::collections::HashSet;
use std::slice;

use fluxmail_engine::compose::same_address;
use fluxmail_engine::{
    DsnNotify, DsnReturn, Envelope, RemoteEdit, RemoteError, RemoteErrorKind, SubmissionStatus,
};
use fluxmail_proto::{MailboxRole, MessageFlags};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::api::{
    Batch, CallId, GetResult, SetResult, nullable, plan, pointer_escape, protocol, single, strings,
    unsent, unsettled, unsupported,
};
use crate::client::{JmapSession, SubmitContext};
use crate::email::{DRAFT, IdentityDoc, format_utc, keyword_object, keyword_patch, role_name};
use crate::filter::sort;
use crate::session::expand;

/// The creation id of the one message or submission a request creates.
const MESSAGE: &str = "m";
const SUBMISSION: &str = "s";

/// An `EmailSubmission/get` response (RFC 8621 §7.1).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Submissions {
    #[serde(default, deserialize_with = "nullable")]
    list: Vec<SubmissionDoc>,
    #[serde(default, deserialize_with = "nullable")]
    not_found: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubmissionDoc {
    id: String,
    #[serde(default)]
    email_id: Option<String>,
    #[serde(default)]
    undo_status: Option<String>,
}

impl JmapSession {
    /// Makes each message's edits; its other keywords stay.
    pub(crate) fn set_flags(&mut self, changes: &[RemoteEdit]) -> Result<(), RemoteError> {
        let updates = changes
            .iter()
            .map(|change| (change.id.clone(), Value::Object(keyword_patch(change))))
            .collect();
        self.update_emails(updates).map(drop)
    }

    /// Marks every email of `ids` read, as few requests as the server's
    /// limits allow; ones that are gone are skipped.
    pub(crate) fn mark_read(&mut self, ids: &[String]) -> Result<(), RemoteError> {
        let mut patch = Map::new();
        patch.insert("keywords/$seen".to_owned(), Value::Bool(true));
        let updates = ids
            .iter()
            .map(|id| (id.clone(), Value::Object(patch.clone())))
            .collect();
        self.update_emails(updates).map(drop)
    }

    /// Takes the messages out of `from` and puts them into `to`. Their ids
    /// stay: a JMAP email is one object in any number of mailboxes.
    pub(crate) fn move_items(
        &mut self,
        ids: &[String],
        from: &str,
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        if from == to {
            return Ok(same_ids(ids, None));
        }
        let mut patch = Map::new();
        patch.insert(mailbox_path(from), Value::Null);
        patch.insert(mailbox_path(to), Value::Bool(true));
        self.patch_all(ids, &patch)
    }

    /// Puts the messages into `to` as well.
    pub(crate) fn copy_items(
        &mut self,
        ids: &[String],
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        let mut patch = Map::new();
        patch.insert(mailbox_path(to), Value::Bool(true));
        self.patch_all(ids, &patch)
    }

    /// Applies `patch` to every email of `ids`; the pairs of the ones the
    /// server had.
    fn patch_all(
        &mut self,
        ids: &[String],
        patch: &Map<String, Value>,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        let updates = ids
            .iter()
            .map(|id| (id.clone(), Value::Object(patch.clone())))
            .collect();
        let done: HashSet<String> = self.update_emails(updates)?.into_iter().collect();
        Ok(same_ids(ids, Some(&done)))
    }

    /// Updates emails, as few requests as the server's limits allow. Returns
    /// the ids updated; an email that is gone is skipped, any other failure
    /// fails the call after the rest has been sent.
    fn update_emails(&mut self, updates: Vec<(String, Value)>) -> Result<Vec<String>, RemoteError> {
        let account = self.account();
        let limits = &self.session.limits;
        let requests = plan(updates, limits.max_set, limits.chunk_calls());
        let mut done = Vec::new();
        let mut failure: Option<RemoteError> = None;
        for request in requests {
            let mut batch = Batch::new();
            let calls: Vec<CallId> = request
                .into_iter()
                .map(|part| {
                    let update: Map<String, Value> = part.into_iter().collect();
                    batch.call(
                        "Email/set",
                        &account,
                        single("update", Value::Object(update)),
                    )
                })
                .collect();
            let reply = self.run(&batch)?;
            for call in &calls {
                let set: SetResult = reply.require(call)?;
                for (id, error) in &set.not_updated {
                    if error.kind != "notFound" {
                        note_failure(
                            &mut failure,
                            error.describe(&format!("cannot update message {id}")),
                        );
                    }
                }
                done.extend(set.updated.into_keys());
            }
        }
        failure.map_or(Ok(done), Err)
    }

    /// Deletes messages from mailbox `folder`: one that is in others too
    /// only leaves it, as the email is the same object in all of them.
    /// Returns the ids of the emails that stay on the server.
    pub(crate) fn destroy_in(
        &mut self,
        ids: &[String],
        folder: &str,
    ) -> Result<Vec<String>, RemoteError> {
        let mut doomed = Vec::new();
        let mut leaving = Vec::new();
        let mut stayed = Vec::new();
        for doc in self.fetch_properties(ids, &["id", "mailboxIds"])? {
            let here = doc.in_folder(folder);
            if here && !doc.elsewhere(folder) {
                doomed.push(doc.id);
                continue;
            }
            if here {
                leaving.push((doc.id.clone(), single(&mailbox_path(folder), Value::Null)));
            }
            stayed.push(doc.id);
        }
        if !leaving.is_empty() {
            self.update_emails(leaving)?;
        }
        if !doomed.is_empty() {
            self.destroy(&doomed)?;
        }
        Ok(stayed)
    }

    /// Deletes messages for good; ones already gone are no failure.
    pub(crate) fn destroy(&mut self, ids: &[String]) -> Result<(), RemoteError> {
        let account = self.account();
        let limits = &self.session.limits;
        let requests = plan(ids.to_vec(), limits.max_set, limits.chunk_calls());
        let mut failure: Option<RemoteError> = None;
        for request in requests {
            let mut batch = Batch::new();
            let calls: Vec<CallId> = request
                .iter()
                .map(|part| batch.call("Email/set", &account, single("destroy", strings(part))))
                .collect();
            let reply = self.run(&batch)?;
            for call in &calls {
                let set: SetResult = reply.require(call)?;
                for (id, error) in &set.not_destroyed {
                    if error.kind != "notFound" {
                        note_failure(
                            &mut failure,
                            error.describe(&format!("cannot delete message {id}")),
                        );
                    }
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// Creates a mailbox, with the JMAP role `role` when it is to be a
    /// special folder (a server that already has that role in another
    /// mailbox refuses); returns its id. A mailbox that is there already is
    /// the one asked for: the answer to its creation may have been lost.
    pub(crate) fn create_folder(
        &mut self,
        parent: Option<&str>,
        name: &str,
        role: Option<MailboxRole>,
    ) -> Result<String, RemoteError> {
        let named = match role {
            Some(role) => Some(
                role_name(role)
                    .ok_or_else(|| unsupported(format!("JMAP has no mailbox role for {role:?}")))?,
            ),
            None => None,
        };
        let account = self.account();
        let mut batch = Batch::new();
        let mut mailbox = json!({ "name": name, "parentId": parent });
        // A server that counts `role` among the server-set properties, as
        // Apache James does, refuses a create that has the key at all.
        if let (Some(role), Some(map)) = (named, mailbox.as_object_mut()) {
            map.insert("role".to_owned(), role.into());
        }
        let call = batch.call(
            "Mailbox/set",
            &account,
            single("create", single(MESSAGE, mailbox)),
        );
        let reply = self.run(&batch)?;
        let set: SetResult = reply.require(&call)?;
        match (set.created_id(MESSAGE), set.not_created.get(MESSAGE)) {
            (Some(id), _) => Ok(id.to_owned()),
            (None, Some(error)) => self
                .list_folders()?
                .into_iter()
                .find(|folder| {
                    folder.name == name
                        && folder.parent.as_deref() == parent
                        && (role.is_none() || folder.role == role)
                })
                .map(|folder| folder.id)
                .ok_or_else(|| error.describe(&format!("cannot create folder {name}"))),
            (None, None) => Err(protocol("the server did not create the folder")),
        }
    }

    /// Renames a mailbox and sets its parent.
    pub(crate) fn rename_folder(
        &mut self,
        id: &str,
        parent: Option<&str>,
        name: &str,
    ) -> Result<(), RemoteError> {
        self.update_mailbox(id, json!({ "name": name, "parentId": parent }), "rename")
    }

    /// Subscribes to a mailbox or drops the subscription.
    pub(crate) fn set_subscribed(&mut self, id: &str, subscribed: bool) -> Result<(), RemoteError> {
        self.update_mailbox(id, json!({ "isSubscribed": subscribed }), "subscribe to")
    }

    fn update_mailbox(&mut self, id: &str, patch: Value, what: &str) -> Result<(), RemoteError> {
        let account = self.account();
        let mut batch = Batch::new();
        let call = batch.call("Mailbox/set", &account, single("update", single(id, patch)));
        let reply = self.run(&batch)?;
        let set: SetResult = reply.require(&call)?;
        match set.not_updated.get(id) {
            Some(error) => Err(error.describe(&format!("cannot {what} folder {id}"))),
            None => Ok(()),
        }
    }

    /// Deletes a mailbox with the messages only it holds; one already gone
    /// is no failure.
    pub(crate) fn delete_folder(&mut self, id: &str) -> Result<(), RemoteError> {
        let account = self.account();
        let mut batch = Batch::new();
        let call = batch.call(
            "Mailbox/set",
            &account,
            json!({ "destroy": [id], "onDestroyRemoveEmails": true }),
        );
        let reply = self.run(&batch)?;
        let set: SetResult = reply.require(&call)?;
        match set.not_destroyed.get(id) {
            Some(error) if error.kind != "notFound" => {
                Err(error.describe(&format!("cannot delete folder {id}")))
            }
            _ => Ok(()),
        }
    }

    /// Uploads `raw` as a blob; returns its id.
    fn upload(&mut self, raw: &[u8]) -> Result<String, RemoteError> {
        if let Some(max) = self.session.limits.max_upload
            && u64::try_from(raw.len()).is_ok_and(|length| length > max)
        {
            return Err(protocol(format!(
                "the message ({} bytes) is larger than the server accepts ({max} bytes)",
                raw.len()
            )));
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Uploaded {
            blob_id: String,
        }
        let url = expand(
            &self.session.upload_url,
            &[("accountId", self.session.account_id.as_str())],
        );
        let bytes = {
            let _place = self.gates.uploads.enter(|| self.http.interrupted())?;
            self.http.upload(&url, "message/rfc822", raw)?
        };
        serde_json::from_slice::<Uploaded>(&bytes)
            .map(|uploaded| uploaded.blob_id)
            .map_err(|error| protocol(format!("malformed upload response: {error}")))
    }

    /// Stores `raw` in `folder`, received at `received` (Unix seconds) when
    /// given, else now; returns the email's id.
    pub(crate) fn append(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
    ) -> Result<String, RemoteError> {
        let blob = self.upload(raw)?;
        let account = self.account();
        let mut batch = Batch::new();
        let import = batch.call(
            "Email/import",
            &account,
            json!({ "emails": { MESSAGE: import_entry(
                &blob,
                folder,
                Value::Object(keyword_object(flags, &[])),
                received,
            ) } }),
        );
        let reply = self.run(&batch)?;
        let set: SetResult = reply.require(&import)?;
        match (set.created_id(MESSAGE), set.not_created.get(MESSAGE)) {
            (Some(id), _) => Ok(id.to_owned()),
            (None, Some(error)) => match &error.existing_id {
                // The account has the same message, but maybe only in other
                // mailboxes (RFC 8621 §4.8).
                Some(existing) if error.kind == "alreadyExists" => {
                    if self
                        .copy_items(slice::from_ref(existing), folder)?
                        .is_empty()
                    {
                        return Err(protocol(
                            "the server has the message, but did not put it into the folder",
                        ));
                    }
                    Ok(existing.clone())
                }
                _ => Err(error.describe("cannot store the message")),
            },
            (None, None) => Err(protocol("the server did not store the message")),
        }
    }

    /// Stores `raw` in `folder` as the replacement of the email `replaces`,
    /// then removes that email. JMAP can run the removal only
    /// unconditionally, so it follows a replacement the server has stored: a
    /// failure on the way leaves both messages, never none. The boolean is
    /// true when the old email is gone.
    pub(crate) fn append_replacing(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
        replaces: &str,
    ) -> Result<(String, bool), RemoteError> {
        let id = self.append(folder, raw, flags, received)?;
        // The server answered that the very message is stored already: it is
        // the replacement, and must stay.
        let removed = id == replaces || self.remove_replaced(replaces, Some(folder));
        Ok((id, removed))
    }

    /// Sends `raw` like [`submit`](Self::submit), then removes the draft
    /// `replaces` it was written in. Whether the draft is gone.
    pub(crate) fn submit_replacing(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        sent_folder: Option<&str>,
        replaces: &str,
    ) -> Result<bool, RemoteError> {
        self.submit(raw, envelope, sent_folder)?;
        // Known from the submission.
        let drafts = self
            .submit
            .as_ref()
            .and_then(|context| context.drafts.clone());
        Ok(self.remove_replaced(replaces, drafts.as_deref()))
    }

    /// Destroys the email a stored replacement stands in for, if it is a
    /// draft in the mailbox `drafts` still. Whether it is gone: otherwise it
    /// is left to the engine, which removes it again and reports what stops
    /// it, as the message the replacement holds is stored or sent.
    fn remove_replaced(&mut self, replaces: &str, drafts: Option<&str>) -> bool {
        self.remove_draft(replaces, drafts).unwrap_or_else(|error| {
            log::warn!("JMAP: cannot remove the replaced message {replaces}: {error}");
            false
        })
    }

    /// Destroys the email `id` if only the mailbox `drafts` holds it and it
    /// is a draft still. A draft is the same email once it is moved or sent:
    /// sending changes its mailbox and its keywords. Whether it is gone.
    fn remove_draft(&mut self, id: &str, drafts: Option<&str>) -> Result<bool, RemoteError> {
        let ids = [id.to_owned()];
        let found = self.fetch_properties(&ids, &["id", "mailboxIds", "keywords"])?;
        let Some(email) = found.first() else {
            return Ok(true);
        };
        let unsent = email.is_draft()
            && drafts.is_some_and(|drafts| email.in_folder(drafts) && !email.elsewhere(drafts));
        if unsent {
            self.destroy(&ids)?;
        }
        Ok(unsent)
    }

    /// Sends `raw` to `envelope`, as the identity of the sender, and keeps
    /// the sent copy in `sent_folder` (none kept when `None`).
    ///
    /// The message is imported as a draft first, for the submission to name
    /// it; the same request then submits it and, when the submission
    /// succeeds, turns the draft into the sent copy (or destroys it).
    pub(crate) fn submit(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        sent_folder: Option<&str>,
    ) -> Result<(), RemoteError> {
        self.submit_message(raw, envelope, sent_folder, sent_folder, None)
            .map(drop)
    }

    /// Sends `raw` like [`submit`](Self::submit) and keeps no copy: the
    /// draft it is imported as, in `staging` when the account has no drafts
    /// folder, is destroyed once it is sent.
    pub(crate) fn submit_unfiled(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        staging: &str,
    ) -> Result<(), RemoteError> {
        self.submit_message(raw, envelope, Some(staging), None, None)
            .map(drop)
    }

    pub(crate) fn submit_delayed(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        sent_folder: Option<&str>,
        seconds: u32,
    ) -> Result<(String, SubmissionStatus), RemoteError> {
        self.refresh_session().map_err(unsent)?;
        let max = self.session.max_delayed_send;
        if max == 0 {
            return Err(unsupported(
                "the account does not support delayed JMAP sending",
            ));
        }
        if seconds == 0 || seconds > max {
            return Err(protocol(format!(
                "the JMAP send delay must be between 1 and {max} seconds"
            )));
        }

        let (account, created) =
            self.submit_message(raw, envelope, sent_folder, sent_folder, Some(seconds))?;
        let id = created
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| unsettled("the server did not return the delayed submission id"))?;
        // The server has accepted the send. Keep its id for reconciliation
        // even if it omitted undoStatus, as in the RFC 8621 §7.5.1 example.
        let status = undo_status(created.get("undoStatus").and_then(Value::as_str))
            .unwrap_or(SubmissionStatus::Pending);
        Ok((format!("{account}/{id}"), status))
    }

    /// Every submission of a message with this `Message-ID`: the email is
    /// what ties the two together, and each attempt to send makes another.
    pub(crate) fn find_submissions(
        &mut self,
        message_id: &str,
    ) -> Result<Vec<String>, RemoteError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Named {
            id: String,
            #[serde(default, deserialize_with = "nullable")]
            message_id: Vec<String>,
        }
        self.refresh_session()?;
        let account = self.account();
        let filter = json!({ "header": ["Message-ID", message_id] });
        let similar = self.query_all("Email/query", &account, &filter, &sort())?;
        // The filter finds the text anywhere in the header (RFC 8621
        // section 4.4.1): the whole id is compared here.
        let mut emails = Vec::new();
        for ids in similar.chunks(self.chunk()) {
            let mut batch = Batch::new();
            let call = batch.call(
                "Email/get",
                &account,
                json!({ "ids": ids, "properties": ["id", "messageId"] }),
            );
            let named: GetResult<Named> = self.run(&batch)?.require(&call)?;
            emails.extend(
                named
                    .list
                    .into_iter()
                    .filter(|email| email.message_id.iter().any(|id| id == message_id))
                    .map(|email| email.id),
            );
        }
        if emails.is_empty() {
            return Ok(Vec::new());
        }
        let filter = json!({ "emailIds": emails });
        let submissions =
            self.query_all("EmailSubmission/query", &account, &filter, &Value::Null)?;
        Ok(submissions
            .into_iter()
            .map(|id| format!("{account}/{id}"))
            .collect())
    }

    pub(crate) fn submission_status(
        &mut self,
        submission: &str,
    ) -> Result<SubmissionStatus, RemoteError> {
        let (account, id) = submission_ids(submission)?;
        self.require_submission_account(account)?;
        let mut batch = Batch::new();
        let call = batch.call(
            "EmailSubmission/get",
            account,
            json!({ "ids": [id], "properties": ["id", "undoStatus"] }),
        );
        let reply = self.run(&batch)?;
        let result: Submissions = reply.require(&call)?;
        if let Some(submission) = result.list.iter().find(|submission| submission.id == id) {
            return undo_status(submission.undo_status.as_deref()).ok_or_else(|| {
                protocol(format!("JMAP submission {id} has an invalid undoStatus"))
            });
        }
        // A server may forget a submission at any time after sending it.
        if result.not_found.iter().any(|gone| gone == id) {
            return Ok(SubmissionStatus::Unknown);
        }
        Err(protocol(format!(
            "the server left out JMAP submission {id}"
        )))
    }

    /// Takes a held message back. The server filed it as sent when it took
    /// the submission, so once the server confirms that it will not go out,
    /// that copy is removed.
    pub(crate) fn cancel_submission(&mut self, submission: &str) -> Result<(), RemoteError> {
        let (account, id) = submission_ids(submission)?;
        self.require_submission_account(account)?;
        let mut batch = Batch::new();
        // Asked before the cancellation: a server may forget the submission
        // right after it.
        let held = batch.call(
            "EmailSubmission/get",
            account,
            json!({ "ids": [id], "properties": ["id", "emailId"] }),
        );
        let call = batch.call(
            "EmailSubmission/set",
            account,
            json!({ "update": single(id, json!({ "undoStatus": "canceled" })) }),
        );
        let reply = self.run(&batch)?;
        let set: SetResult = reply.require(&call)?;
        if let Some(error) = set.not_updated.get(id) {
            // The queue can stop retrying only when JMAP explicitly refused to undo.
            if error.kind == "cannotUnsend" {
                return Err(protocol("cannotUnsend"));
            }
            return Err(error.describe(&format!("cannot cancel JMAP submission {id}")));
        }
        if !set.updated.contains_key(id) {
            return Err(protocol(format!(
                "the server did not confirm cancellation of JMAP submission {id}"
            )));
        }
        let email = reply.require(&held).map(|held: Submissions| {
            held.list
                .into_iter()
                .find(|submission| submission.id == id)
                .and_then(|submission| submission.email_id)
        });
        match email {
            Ok(Some(email)) => self.discard(account, &email),
            Ok(None) => log::warn!("JMAP: the server names no message of submission {id}"),
            Err(error) => log::warn!("JMAP: cannot find the message of submission {id}: {error}"),
        }
        Ok(())
    }

    fn require_submission_account(&mut self, account: &str) -> Result<(), RemoteError> {
        self.refresh_session()?;
        if account != self.session.account_id {
            return Err(protocol(
                "the JMAP submission belongs to a different account",
            ));
        }
        Ok(())
    }

    /// `staging` holds the message until it is sent when the account has no
    /// drafts folder; `sent_folder` keeps the sent copy, if one is wanted.
    fn submit_message(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        staging: Option<&str>,
        sent_folder: Option<&str>,
        hold: Option<u32>,
    ) -> Result<(String, Value), RemoteError> {
        if !self.session.submission {
            return Err(protocol(
                "the account cannot send over JMAP (no submission capability)",
            ));
        }
        if envelope.dsn.is_some()
            && self
                .session
                .smtp_extensions
                .as_ref()
                .is_some_and(|extensions| !extensions.iter().any(|name| name == "DSN"))
        {
            return Err(unsupported(
                "the server does not offer delivery status notifications (no DSN extension)",
            ));
        }
        if envelope.hold_until.is_some() {
            if hold.is_some() {
                return Err(protocol(
                    "a message is held for a delay or until a time, not both",
                ));
            }
            // Never sent at once: a server that holds no message until a time
            // refuses it.
            if self.session.future_release.is_none() {
                return Err(unsupported(
                    "the server does not hold messages for later release (no FUTURERELEASE extension)",
                ));
            }
        }
        let (identity, drafts) = self
            .sender(&envelope.from, envelope.identity.as_deref())
            .map_err(unsent)?;
        let Some(staging) = drafts.as_deref().or(staging) else {
            return Err(protocol(
                "the account has no drafts folder and no sent folder to stage the message in",
            ));
        };
        let account = self.account();
        if hold.is_some() {
            self.require_submission_account(&account).map_err(unsent)?;
        }
        let blob = self.upload(raw).map_err(unsent)?;

        let mut batch = Batch::new();
        let import = batch.call(
            "Email/import",
            &account,
            json!({ "emails": { MESSAGE: import_entry(
                &blob,
                staging,
                json!({ DRAFT: true, "$seen": true }),
                None,
            ) } }),
        );
        let mut args = json!({ "create": { SUBMISSION: {
            "identityId": identity,
            "emailId": format!("#{MESSAGE}"),
            "envelope": envelope_json(envelope, hold),
        } } });
        if let Some(map) = args.as_object_mut() {
            let (key, value) = after_sending(staging, sent_folder);
            map.insert(key.to_owned(), value);
        }
        let submit = batch.call("EmailSubmission/set", &account, args);
        let reply = self
            .run_sending(&batch)
            .inspect_err(|_| self.submit = None)?;

        let imported: SetResult = reply.require_sending(&import)?;
        let Some(email_id) = imported.created_id(MESSAGE).map(str::to_owned) else {
            // A mailbox that is gone may be what the cached drafts folder was.
            self.submit = None;
            return Err(match imported.not_created.get(MESSAGE) {
                Some(error) => error.describe("the server refused the message"),
                None => unsettled("the server did not say whether it stored the message to send"),
            });
        };
        let mut submitted: SetResult = match reply.require_sending(&submit) {
            Ok(set) => set,
            Err(error) => {
                // With the outcome open, the email may be the sent copy.
                if error.kind != RemoteErrorKind::Unreachable {
                    self.discard(&account, &email_id);
                }
                return Err(error);
            }
        };
        if let Some(created) = submitted.created.remove(SUBMISSION) {
            // The implicit `Email/set` that applies `onSuccess…` follows
            // the submission's response under the same call id.
            let follow_up = submit.with_method("Email/set");
            if let Ok(set) = reply.get::<SetResult>(&follow_up) {
                for (id, error) in set.not_updated.iter().chain(&set.not_destroyed) {
                    log::warn!(
                        "JMAP: the message {id} was accepted but could not be filed: {}",
                        error.kind
                    );
                }
            }
            return Ok((account, created));
        }
        // What the server says of the sender or the recipients may mean the
        // cached identities are out of date.
        self.submit = None;
        let Some(error) = submitted.not_created.get(SUBMISSION) else {
            return Err(unsettled(
                "the server did not say whether it took the message for sending",
            ));
        };
        self.discard(&account, &email_id);
        Err(error.describe("the server refused to send the message"))
    }

    /// Removes a message staged for sending that was not sent. The failure
    /// to send is the error worth reporting, so this one only gets logged.
    fn discard(&mut self, account: &str, email_id: &str) {
        let removal = self
            .require_submission_account(account)
            .and_then(|()| self.destroy(&[email_id.to_owned()]));
        if let Err(error) = removal {
            log::warn!("JMAP: cannot remove the unsent message {email_id}: {error}");
        }
    }

    /// The identity that sends the message, and the drafts mailbox: the
    /// server's identity `wanted` when there is one, else the one that sends
    /// as `from`.
    pub(crate) fn sender(
        &mut self,
        from: &str,
        wanted: Option<&str>,
    ) -> Result<(String, Option<String>), RemoteError> {
        if wanted.is_none()
            && let Some(context) = &self.submit
            && let Some(id) = pick_identity(&context.identities, from)
        {
            return Ok((id, context.drafts.clone()));
        }
        // An explicit selection may have been queued on this device before
        // the address changed elsewhere. Check the current document, never
        // another identity that happens to cover the old address.
        let context = self.load_submit_context()?;
        let found = match wanted {
            Some(id) => context
                .identities
                .iter()
                .find(|identity| identity.id == id)
                .and_then(|identity| pick_identity(slice::from_ref(identity), from)),
            None => pick_identity(&context.identities, from),
        }
        .map(|id| (id, context.drafts.clone()));
        let known: Vec<&str> = context
            .identities
            .iter()
            .map(|identity| identity.email.as_str())
            .collect();
        let known = known.join(", ");
        self.submit = Some(context);
        found.ok_or_else(|| {
            protocol(match wanted {
                Some(id) => format!(
                    "the account has no identity {id} that sends as {from} (it has: {known})"
                ),
                None => format!("no identity of the account sends as {from} (it has: {known})"),
            })
        })
    }

    fn load_submit_context(&mut self) -> Result<SubmitContext, RemoteError> {
        let account = self.account();
        let mut batch = Batch::new();
        let identities = batch.call("Identity/get", &account, json!({ "ids": null }));
        let mailboxes = batch.call(
            "Mailbox/get",
            &account,
            json!({ "ids": null, "properties": ["id", "role"] }),
        );
        let reply = self.run(&batch)?;
        let identities: GetResult<IdentityDoc> = reply.require(&identities)?;
        let (_, mailboxes) = self.every_mailbox(&reply, &mailboxes, &["id", "role"])?;
        let drafts = mailboxes
            .into_iter()
            .find(|mailbox| {
                mailbox
                    .role
                    .as_deref()
                    .is_some_and(|role| role.eq_ignore_ascii_case("drafts"))
            })
            .map(|mailbox| mailbox.id);
        Ok(SubmitContext {
            identities: identities.list,
            drafts,
        })
    }
}

/// Keeps in `failure` the error a call over several emails reports. One that
/// may pass outranks a refusal: the engine then repeats the call, which is
/// harmless for the emails already done, instead of giving all of them up.
fn note_failure(failure: &mut Option<RemoteError>, error: RemoteError) {
    if failure
        .as_ref()
        .is_none_or(|known| known.is_refusal() && !error.is_refusal())
    {
        *failure = Some(error);
    }
}

/// JMAP ids exclude `/` (RFC 8620 §1.2). Scope the durable id to its account.
fn submission_ids(submission: &str) -> Result<(&str, &str), RemoteError> {
    submission
        .split_once('/')
        .ok_or_else(|| protocol("the JMAP submission reference is missing its account id"))
}

fn undo_status(value: Option<&str>) -> Option<SubmissionStatus> {
    match value {
        Some("pending") => Some(SubmissionStatus::Pending),
        Some("final") => Some(SubmissionStatus::Final),
        Some("canceled") => Some(SubmissionStatus::Canceled),
        _ => None,
    }
}

/// The submission envelope (RFC 8621 §7). HOLDFOR (RFC 4865) and delivery
/// status notifications (RFC 3461) use SMTP parameters without xtext encoding.
fn envelope_json(envelope: &Envelope, hold: Option<u32>) -> Value {
    let mut mail_from = Map::new();
    mail_from.insert("email".into(), json!(envelope.from));
    let mut parameters = Map::new();
    if let Some(seconds) = hold {
        parameters.insert("HOLDFOR".into(), json!(seconds.to_string()));
    }
    if let Some(at) = envelope.hold_until {
        parameters.insert("HOLDUNTIL".into(), json!(format_utc(at)));
    }
    let mut notify = None;
    if let Some(dsn) = &envelope.dsn {
        // DSN parameters share MAIL FROM with HOLDFOR.
        match dsn.ret {
            Some(DsnReturn::Full) => parameters.insert("RET".into(), json!("FULL")),
            Some(DsnReturn::Headers) => parameters.insert("RET".into(), json!("HDRS")),
            None => None,
        };
        if let Some(id) = &dsn.envelope_id {
            parameters.insert("ENVID".into(), json!(id));
        }
        notify = match dsn.notify {
            DsnNotify::Never => Some("NEVER".to_owned()),
            DsnNotify::On {
                success,
                failure,
                delay,
            } => {
                let wanted: Vec<&str> =
                    [(success, "SUCCESS"), (failure, "FAILURE"), (delay, "DELAY")]
                        .into_iter()
                        .filter(|(on, _)| *on)
                        .map(|(_, name)| name)
                        .collect();
                (!wanted.is_empty()).then(|| wanted.join(","))
            }
        };
    }
    if !parameters.is_empty() {
        mail_from.insert("parameters".into(), Value::Object(parameters));
    }
    let recipients: Vec<Value> = envelope
        .recipients
        .iter()
        .map(|address| match &notify {
            Some(notify) => json!({ "email": address, "parameters": { "NOTIFY": notify } }),
            None => json!({ "email": address }),
        })
        .collect();
    json!({ "mailFrom": Value::Object(mail_from), "rcptTo": recipients })
}

/// What the server does with the staged email once it is sent: becomes the
/// sent copy in `sent_folder`, or goes away when there is none.
fn after_sending(staging: &str, sent_folder: Option<&str>) -> (&'static str, Value) {
    match sent_folder {
        Some(sent) => {
            let mut patch = Map::new();
            patch.insert(format!("keywords/{}", pointer_escape(DRAFT)), Value::Null);
            if staging != sent {
                patch.insert(mailbox_path(staging), Value::Null);
                patch.insert(mailbox_path(sent), Value::Bool(true));
            }
            (
                "onSuccessUpdateEmail",
                single(&format!("#{SUBMISSION}"), Value::Object(patch)),
            )
        }
        None => (
            "onSuccessDestroyEmail",
            Value::Array(vec![Value::String(format!("#{SUBMISSION}"))]),
        ),
    }
}

/// The `Email/import` entry that stores `blob` in `mailbox`, received at
/// `received` (Unix seconds) when given.
fn import_entry(blob: &str, mailbox: &str, keywords: Value, received: Option<i64>) -> Value {
    let mut entry = json!({
        "blobId": blob,
        "mailboxIds": single(mailbox, true),
        "keywords": keywords,
    });
    if let (Some(at), Some(map)) = (received, entry.as_object_mut()) {
        map.insert("receivedAt".to_owned(), json!(format_utc(at)));
    }
    entry
}

/// The identity to send as `from`: one with exactly that address, else one
/// for the whole domain (`*@example.com`, RFC 8621 §6).
fn pick_identity(identities: &[IdentityDoc], from: &str) -> Option<String> {
    let exact = identities
        .iter()
        .find(|identity| same_address(&identity.email, from));
    let wildcard = || {
        let (_, domain) = from.rsplit_once('@')?;
        let any = format!("*@{domain}");
        identities
            .iter()
            .find(|identity| same_address(&identity.email, &any))
    };
    exact.or_else(wildcard).map(|identity| identity.id.clone())
}

/// The patch path of a mailbox membership.
fn mailbox_path(mailbox: &str) -> String {
    format!("mailboxIds/{}", pointer_escape(mailbox))
}

/// `(id, id)` for each of `ids` that is in `only` (all, when `None`).
fn same_ids(ids: &[String], only: Option<&HashSet<String>>) -> Vec<(String, String)> {
    ids.iter()
        .filter(|id| only.is_none_or(|set| set.contains(*id)))
        .map(|id| (id.clone(), id.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(id: &str, email: &str) -> IdentityDoc {
        serde_json::from_value(json!({ "id": id, "email": email })).unwrap()
    }

    #[test]
    fn the_exact_address_beats_the_wildcard() {
        let identities = [
            identity("w", "*@example.com"),
            identity("a", "Ada@Example.com"),
        ];
        assert_eq!(
            pick_identity(&identities, "ada@example.com").as_deref(),
            Some("a")
        );
        assert_eq!(
            pick_identity(&identities, "bob@EXAMPLE.com").as_deref(),
            Some("w")
        );
        assert_eq!(pick_identity(&identities, "bob@other.org"), None);
        assert_eq!(pick_identity(&identities, "no-at-sign"), None);
    }

    #[test]
    fn identity_selection_matches_an_international_domain_on_the_wire() {
        let identities = [
            identity("w", "*@Bücher.example"),
            identity("a", "Ada+Team@Bücher.example"),
        ];
        assert_eq!(
            pick_identity(&identities, "ada+team@xn--bcher-kva.example").as_deref(),
            Some("a")
        );
        assert_eq!(
            pick_identity(&identities, "other@XN--BCHER-KVA.EXAMPLE").as_deref(),
            Some("w")
        );
    }

    #[test]
    fn a_sent_copy_replaces_the_draft_in_one_patch() {
        let (key, value) = after_sending("drafts", Some("sent"));
        assert_eq!(key, "onSuccessUpdateEmail");
        assert_eq!(
            value,
            json!({"#s": {
                "keywords/$draft": null,
                "mailboxIds/drafts": null,
                "mailboxIds/sent": true
            }})
        );
    }

    #[test]
    fn staging_in_the_sent_folder_only_drops_the_draft_keyword() {
        let (_, value) = after_sending("sent", Some("sent"));
        assert_eq!(value, json!({"#s": {"keywords/$draft": null}}));
    }

    #[test]
    fn without_a_sent_folder_the_staged_email_goes_away() {
        let (key, value) = after_sending("drafts", None);
        assert_eq!(key, "onSuccessDestroyEmail");
        assert_eq!(value, json!(["#s"]));
    }

    #[test]
    fn mailbox_ids_are_escaped_in_patch_paths() {
        assert_eq!(mailbox_path("a/b~c"), "mailboxIds/a~1b~0c");
    }
}

#[cfg(test)]
mod envelope_tests {
    use fluxmail_engine::DsnRequest;

    use super::*;

    #[test]
    fn a_plain_envelope_has_no_parameters() {
        let envelope = Envelope::new("a@x.test", vec!["b@y.test".into(), "c@y.test".into()]);
        assert_eq!(
            envelope_json(&envelope, None),
            json!({
                "mailFrom": {"email": "a@x.test"},
                "rcptTo": [{"email": "b@y.test"}, {"email": "c@y.test"}]
            })
        );
    }

    #[test]
    fn never_and_empty_choices_map_to_their_smtp_forms() {
        let never = DsnRequest {
            notify: DsnNotify::Never,
            ret: Some(DsnReturn::Full),
            envelope_id: None,
        };
        let envelope = Envelope::new("a@x.test", vec!["b@y.test".into()]).with_dsn(never);
        assert_eq!(
            envelope_json(&envelope, None),
            json!({
                "mailFrom": {"email": "a@x.test", "parameters": {"RET": "FULL"}},
                "rcptTo": [{"email": "b@y.test", "parameters": {"NOTIFY": "NEVER"}}]
            })
        );
        // Nothing chosen leaves the choice to the server: no parameter.
        let open = DsnRequest {
            notify: DsnNotify::On {
                success: false,
                failure: false,
                delay: false,
            },
            ret: None,
            envelope_id: None,
        };
        let envelope = Envelope::new("a@x.test", vec!["b@y.test".into()]).with_dsn(open);
        assert_eq!(
            envelope_json(&envelope, None)["rcptTo"],
            json!([{"email": "b@y.test"}])
        );
        assert_eq!(
            envelope_json(&envelope, None)["mailFrom"],
            json!({"email": "a@x.test"})
        );
    }
}
