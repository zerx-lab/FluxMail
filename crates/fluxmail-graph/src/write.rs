//! Changing and sending messages.

use std::borrow::Cow;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{Envelope, RemoteError, RemoteErrorKind};
use fluxmail_proto::MessageFlags;
use mail_parser::MessageParser;
use serde_json::{Value, json};
use ureq::http::Method;

use crate::batch::{Answer, Call};
use crate::http::{Body, Reply, protocol, segment, unsupported};
use crate::large::MIME_LIMIT;
use crate::session::GraphSession;
use crate::stamp;
use crate::wire::{Id, PROP_VERB};

/// `PidTagDeferredSendTime`: the time Exchange sends a message at.
const PROP_DEFERRED_SEND: &str = "SystemTime 0x3FEF";

/// `PidTagMessageDeliveryTime`: what Graph reports as `receivedDateTime`.
const PROP_DELIVERY_TIME: &str = "SystemTime 0x0E06";

/// `PidTagClientSubmitTime`: what Graph reports as `sentDateTime`.
const PROP_SUBMIT_TIME: &str = "SystemTime 0x0039";

/// `isRead` and `flag`: what a message's flags are to Graph, and its
/// categories when `categories` is given. Graph has no draft flag to set: a
/// message is a draft until it is sent.
fn flag_fields(flags: MessageFlags, categories: Option<&[String]>) -> Value {
    let mut fields = json!({
        "isRead": flags.seen,
        "flag": { "flagStatus": if flags.flagged { "flagged" } else { "notFlagged" } },
    });
    if let (Some(categories), Some(map)) = (categories, fields.as_object_mut()) {
        map.insert("categories".to_owned(), json!(categories));
    }
    fields
}

/// The `PidTagLastVerbExecuted` that records `flags`, when they can be
/// recorded. The property keeps one verb: the last thing done to the
/// message. A message both answered and forwarded keeps whichever the server
/// has, and neither flag is ever cleared: a verb is history, not a toggle.
fn verb(flags: MessageFlags) -> Option<Value> {
    verb_property(flags).map(|property| json!({ "singleValueExtendedProperties": [property] }))
}

fn verb_property(flags: MessageFlags) -> Option<Value> {
    let verb = match (flags.answered, flags.forwarded) {
        (true, false) => "102",
        (false, true) => "104",
        _ => return None,
    };
    Some(json!({ "id": PROP_VERB, "value": verb }))
}

/// The extended properties a stored message needs beyond its flags, as a
/// `PATCH` body: the verb, and the time it was received (`received`, Unix
/// seconds) as both its delivery and its submit time, so that a message
/// imported or copied from another mailbox keeps its date. `None` when
/// there is nothing to set.
fn extended(flags: MessageFlags, received: Option<i64>) -> Option<Value> {
    let mut properties: Vec<Value> = verb_property(flags).into_iter().collect();
    if let Some(at) = received {
        let time = stamp::format(at);
        properties.push(json!({ "id": PROP_DELIVERY_TIME, "value": time }));
        properties.push(json!({ "id": PROP_SUBMIT_TIME, "value": time }));
    }
    (!properties.is_empty()).then(|| json!({ "singleValueExtendedProperties": properties }))
}

/// Whether `address` can stand in a header as it is.
fn is_plain_address(address: &str) -> bool {
    !address.is_empty()
        && !address.chars().any(|c| {
            c.is_control() || c.is_whitespace() || matches!(c, ',' | '<' | '>' | '"' | ';')
        })
}

/// `raw`, with the envelope recipients its headers do not name added as a
/// `Bcc` header. `sendMail` takes its recipients from the message, so a blind
/// copy named only in the envelope would otherwise not be sent; Exchange
/// removes `Bcc` from what it delivers.
fn with_bcc<'a>(raw: &'a [u8], envelope: &Envelope) -> Result<Cow<'a, [u8]>, RemoteError> {
    if let Some(bad) = envelope
        .recipients
        .iter()
        .find(|address| !is_plain_address(address))
    {
        return Err(protocol(format!("{bad:?} is not a recipient address")));
    }
    let Some(message) = MessageParser::new().parse_headers(raw) else {
        return Ok(Cow::Borrowed(raw));
    };
    let named = |address: &str| {
        [message.to(), message.cc(), message.bcc()]
            .into_iter()
            .flatten()
            .any(|list| list.contains(address))
    };
    let missing: Vec<&str> = envelope
        .recipients
        .iter()
        .map(String::as_str)
        .filter(|address| !named(address))
        .collect();
    if missing.is_empty() {
        return Ok(Cow::Borrowed(raw));
    }
    let mut out = format!("Bcc: {}\r\n", missing.join(", ")).into_bytes();
    out.extend_from_slice(raw);
    Ok(Cow::Owned(out))
}

impl GraphSession {
    pub(crate) fn set_flags(
        &self,
        changes: &[(String, MessageFlags, Vec<String>)],
    ) -> Result<(), RemoteError> {
        let mut calls = Vec::with_capacity(changes.len());
        for (id, flags, keywords) in changes {
            let target = self.http.under(&format!("/messages/{}", segment(id)));
            let fields = flag_fields(*flags, Some(keywords));
            let first = calls.len();
            calls.push(Call::patch(target.clone(), fields));
            // Its own request: a server that refuses the verb must not
            // undo the flags. It runs after them, since two changes to one
            // message at once can conflict.
            if let Some(verb) = verb(*flags) {
                calls.push(Call::patch(target, verb).after(first));
            }
        }
        // A message that is gone has no flags to set, and so no verb (424:
        // what it waited for was not done).
        self.first_failure(calls, &[404, 424])
    }

    /// Moves the messages to the Focused tab or the Other tab of the Inbox
    /// (`inferenceClassification`). A message that is gone has none to set.
    pub(crate) fn set_focused(&self, ids: &[String], focused: bool) -> Result<(), RemoteError> {
        let class = if focused { "focused" } else { "other" };
        let calls = ids
            .iter()
            .map(|id| {
                Call::patch(
                    self.message_target(id),
                    json!({ "inferenceClassification": class }),
                )
            })
            .collect();
        self.first_failure(calls, &[404])
    }

    /// Marks the messages read: one `PATCH` each, in `$batch` requests.
    pub(crate) fn mark_read(&self, ids: &[String]) -> Result<(), RemoteError> {
        let calls = ids
            .iter()
            .map(|id| {
                let target = self.http.under(&format!("/messages/{}", segment(id)));
                Call::patch(target, json!({ "isRead": true }))
            })
            .collect();
        // A message that is gone has nothing to mark.
        self.first_failure(calls, &[404])
    }

    /// Runs `calls` and returns the first failure other than the statuses in
    /// `tolerated`, after all of them ran.
    fn first_failure(&self, calls: Vec<Call>, tolerated: &[u16]) -> Result<(), RemoteError> {
        let mut failure = None;
        for answer in self.http.batch(&calls)? {
            if !answer.is_success() && !tolerated.contains(&answer.status) && failure.is_none() {
                failure = Some(answer.error());
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// Moves or copies (`action`) messages to `to`; Graph answers each with
    /// the message in its new place.
    pub(crate) fn relocate(
        &self,
        ids: &[String],
        to: &str,
        action: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        let copying = action == "copy";
        let calls: Vec<Call> = ids
            .iter()
            .map(|id| {
                let call = Call::post(
                    self.http
                        .under(&format!("/messages/{}/{action}", segment(id))),
                    Some(json!({ "destinationId": to })),
                );
                // A message moved twice to one place stays where it is (ids
                // are stable); a copy made twice is two copies.
                if copying { call } else { call.idempotent() }
            })
            .collect();
        let mut placed = Vec::with_capacity(ids.len());
        let answers = self.http.batch_settled(&calls).map_err(|error| {
            // A batch-level error can hide a copy that was already made.
            if copying && error.kind == RemoteErrorKind::Protocol {
                uncertain_copy(error)
            } else {
                error
            }
        })?;
        // Copies that landed are not in the error a failed sibling raises:
        // the engine is told that what was copied is unknown, not that
        // nothing was.
        let landed = copying && answers.iter().any(Answer::is_success);
        for (id, answer) in ids.iter().zip(answers) {
            let unknown = answer.outcome_unknown();
            let answer = answer.ok().map_err(|error| {
                if copying && (landed || unknown) {
                    uncertain_copy(error)
                } else {
                    error
                }
            })?;
            let Id { id: new } = answer.json().map_err(|error| {
                if copying {
                    uncertain_copy(error)
                } else {
                    error
                }
            })?;
            placed.push((id.clone(), new));
        }
        Ok(placed)
    }

    pub(crate) fn destroy(&self, ids: &[String]) -> Result<(), RemoteError> {
        let calls = ids
            .iter()
            .map(|id| {
                Call::post(
                    self.http
                        .under(&format!("/messages/{}/permanentDelete", segment(id))),
                    None,
                )
                // Gone already is as good as gone.
                .idempotent()
            })
            .collect();
        // Gone already is as good as gone.
        self.first_failure(calls, &[404])
    }

    /// Uploads `raw` as a MIME message. Graph files such a message as a
    /// draft whatever the folder; flags other than that, and the date
    /// `received` names, are set right after, in one more batch.
    pub(crate) fn append(
        &self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
    ) -> Result<String, RemoteError> {
        let id = self.create_message(&self.folder_messages(folder), raw)?;
        self.first_failure(
            Self::stored_calls(&self.message_target(&id), flags, received),
            &[],
        )?;
        Ok(id)
    }

    /// Stores `raw` as [`Self::append`] does, and takes `replaces` out in the
    /// same batch, after the new message is complete: a draft saved over
    /// another is then never seen twice. The boolean is whether the old one
    /// is gone. A new message that cannot be finished is deleted again, so a
    /// retry does not pile them up.
    pub(crate) fn append_replacing(
        &self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
        replaces: &str,
    ) -> Result<(String, bool), RemoteError> {
        let id = self.create_message(&self.folder_messages(folder), raw)?;
        let mut calls = Self::stored_calls(&self.message_target(&id), flags, received);
        let stored = calls.len();
        calls.push(
            Call::post(
                self.http
                    .under(&format!("/messages/{}/permanentDelete", segment(replaces))),
                None,
            )
            .idempotent()
            .after(stored.saturating_sub(1)),
        );
        let answers = match self.http.batch_settled(&calls) {
            Ok(answers) => answers,
            Err(error) => {
                drop(self.destroy(std::slice::from_ref(&id)));
                return Err(error);
            }
        };
        let mut answers = answers.into_iter();
        for answer in answers.by_ref().take(stored) {
            if let Err(error) = answer.ok() {
                drop(self.destroy(std::slice::from_ref(&id)));
                return Err(error);
            }
        }
        // Gone already is as good as gone; a draft that cannot be removed now
        // is the engine's to remove, and to report.
        let removed = answers
            .next()
            .is_some_and(|answer| answer.is_success() || answer.status == 404);
        Ok((id, removed))
    }

    /// Sends `raw` as [`Self::submit`] does, then takes the draft it replaces
    /// out. Graph cannot change a draft's MIME content, so a draft that
    /// stands for what is sent is removed rather than patched into it. The
    /// boolean is whether it is gone.
    pub(crate) fn submit_replacing(
        &self,
        raw: &[u8],
        envelope: &Envelope,
        replaces: &str,
    ) -> Result<bool, RemoteError> {
        self.submit(raw, envelope)?;
        // The message is out: a draft that cannot be removed now is the
        // engine's to remove, and to report.
        Ok(self.destroy(&[replaces.to_owned()]).is_ok())
    }

    fn folder_messages(&self, folder: &str) -> String {
        self.http
            .under(&format!("/mailFolders/{}/messages", segment(folder)))
    }

    fn message_target(&self, id: &str) -> String {
        self.http.under(&format!("/messages/{}", segment(id)))
    }

    /// The requests that finish a message uploaded as a draft: its flags,
    /// then the properties that go beyond them (after them: two changes to
    /// one message at once can conflict). A server that refuses the extra
    /// properties must not undo the flags.
    fn stored_calls(target: &str, flags: MessageFlags, received: Option<i64>) -> Vec<Call> {
        let mut calls = vec![Call::patch(target.to_owned(), flag_fields(flags, None))];
        if let Some(properties) = extended(flags, received) {
            calls.push(Call::patch(target.to_owned(), properties).after(0));
        }
        calls
    }

    /// Sends `raw` as the mailbox's owner: Graph takes the sender from the
    /// message's `From`, so the envelope's is not used. Graph files the sent
    /// copy in Sent Items itself. A message too large for `sendMail` is made
    /// a draft first, its attachments uploaded to it, and then sent.
    pub(crate) fn submit(&self, raw: &[u8], envelope: &Envelope) -> Result<(), RemoteError> {
        refuse_dsn(envelope)?;
        let raw = with_bcc(raw, envelope)?;
        if let Some(at) = envelope.hold_until {
            return self.send_deferred(&raw, at);
        }
        if raw.len() > MIME_LIMIT {
            let id = self.create_message(&self.http.under("/messages"), &raw)?;
            return self.send_draft(&id);
        }
        let encoded = STANDARD.encode(raw.as_ref());
        let url = self.http.url(&self.http.under("/sendMail"));
        self.http
            .send(Method::POST, &url, &Body::Mime(&encoded), None)?
            .ok()?;
        Ok(())
    }

    /// Holds `raw` until `envelope.hold_until` like [`Self::submit`] does, and
    /// returns the name that [`Self::submission_status`] and
    /// [`Self::cancel_submission`] find the message by: its `Message-ID`.
    /// Until that time the message waits in the Outbox, and deleting it there
    /// takes it back.
    pub(crate) fn submit_delayed(
        &self,
        raw: &[u8],
        envelope: &Envelope,
    ) -> Result<String, RemoteError> {
        refuse_dsn(envelope)?;
        let at = envelope
            .hold_until
            .ok_or_else(|| unsupported("a held send needs the time it is sent at"))?;
        let raw = with_bcc(raw, envelope)?;
        let message_id = MessageParser::default()
            .parse_headers(raw.as_ref())
            .and_then(|message| message.message_id().map(|id| format!("<{id}>")))
            .ok_or_else(|| unsupported("a held message needs a Message-ID to be found by"))?;
        self.send_deferred(&raw, at)?;
        Ok(message_id)
    }

    /// Makes `raw` a draft, sets its deferred send time and sends it: Graph
    /// holds the message until then. A draft left by a step that failed is
    /// deleted, so a retry does not pile them up.
    fn send_deferred(&self, raw: &[u8], at: i64) -> Result<(), RemoteError> {
        let id = self.create_message(&self.http.under("/messages"), raw)?;
        let target = self.http.under(&format!("/messages/{}", segment(&id)));
        let property = json!({
            "singleValueExtendedProperties": [
                { "id": PROP_DEFERRED_SEND, "value": stamp::format(at) }
            ]
        });
        let set = self
            .http
            .send_json(Method::PATCH, &target, &property)
            .and_then(Reply::ok);
        if let Err(error) = set {
            drop(self.destroy(std::slice::from_ref(&id)));
            return Err(error);
        }
        self.send_draft(&id)
    }
}

/// Graph's `sendMail` has no way to ask for delivery status notifications.
fn refuse_dsn(envelope: &Envelope) -> Result<(), RemoteError> {
    if envelope.dsn.is_some() {
        return Err(unsupported(
            "Graph's sendMail cannot ask for delivery status notifications",
        ));
    }
    Ok(())
}

fn uncertain_copy(error: RemoteError) -> RemoteError {
    let wait = error.retry_after;
    let uncertain = RemoteError::new(
        RemoteErrorKind::Unreachable,
        format!("Microsoft Graph's copy result is unknown: {error}"),
    );
    match wait {
        Some(wait) => uncertain.with_retry_after(wait),
        None => uncertain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(recipients: &[&str]) -> Envelope {
        Envelope::new(
            "me@example.com",
            recipients.iter().map(|r| (*r).to_owned()).collect(),
        )
    }

    const RAW: &[u8] = b"From: me@example.com\r\nTo: Ann <ann@example.com>\r\nCc: cc@example.com\r\nSubject: hi\r\n\r\nbody\r\n";

    #[test]
    fn recipients_the_headers_name_need_nothing_added() {
        let out = with_bcc(RAW, &envelope(&["ann@example.com", "CC@example.com"])).unwrap();
        assert!(matches!(out, Cow::Borrowed(_)));
    }

    #[test]
    fn blind_copies_become_a_bcc_header() {
        let out = with_bcc(
            RAW,
            &envelope(&["ann@example.com", "b1@example.com", "b2@example.com"]),
        )
        .unwrap();
        let text = String::from_utf8(out.into_owned()).unwrap();
        assert!(
            text.starts_with("Bcc: b1@example.com, b2@example.com\r\nFrom: me@example.com\r\n")
        );
        assert!(text.ends_with("\r\n\r\nbody\r\n"));
    }

    #[test]
    fn a_recipient_cannot_smuggle_headers() {
        for bad in ["a@b.c\r\nX-Evil: 1", "a@b.c, d@e.f", "", "<a@b.c>"] {
            assert!(with_bcc(RAW, &envelope(&[bad])).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_verb_is_written_only_for_exactly_one_of_answered_and_forwarded() {
        let flags = |answered, forwarded| MessageFlags {
            answered,
            forwarded,
            ..MessageFlags::default()
        };
        let value = |flags| {
            verb(flags).map(|body| body["singleValueExtendedProperties"][0]["value"].clone())
        };
        assert_eq!(value(flags(true, false)), Some(json!("102")));
        assert_eq!(value(flags(false, true)), Some(json!("104")));
        assert_eq!(value(flags(true, true)), None);
        assert_eq!(value(flags(false, false)), None);
    }
}
