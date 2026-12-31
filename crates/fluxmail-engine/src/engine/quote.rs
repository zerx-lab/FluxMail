//! Answering and forwarding: the draft that quotes a stored message.
//!
//! The draft is a starting point, nothing is saved: the person edits it
//! and sends it back as [`Command::SendMessage`](fluxmail_proto::Command::SendMessage)
//! or keeps it as a draft. Its `reply_of` or `forward_of` makes the
//! threading headers and the answered or forwarded flag follow when it is
//! sent.

use fluxmail_proto::{
    Attachment, AttachmentContent, Correspondent, Draft, Identity, MailboxRole, MessageSummary,
    NewAttachment, QuoteKind, QuoteRequest, QuotedBody,
};

use super::Engine;
use super::outgoing::{
    addressed_identity, choose_identity, configured, ensure_identity, html_signature,
    text_signature,
};
use crate::compose::quote::{self, Original};
use crate::compose::same_address;
use crate::sanitize::{self, Remote};
use crate::{Error, parse};

impl Engine {
    /// A draft that answers or forwards the message as `request` asks, and
    /// its quote without the signature when it holds one.
    pub(super) fn quoted_draft(
        &self,
        request: &QuoteRequest,
    ) -> Result<(Draft, Option<QuotedBody>), Error> {
        let message = request.message;
        let body = self.message_body(message)?;
        let (
            summary,
            account,
            identity,
            own,
            ambiguous,
            (text_signature, html_signature, position),
        ) = {
            let mut storage = self.shared.lock()?;
            let summary = storage
                .summaries(&[message])?
                .into_iter()
                .next()
                .ok_or(Error::MessageNotFound(message))?;
            let account = configured(&*storage, summary.account)?;
            ensure_identity(&mut storage, &account)?;
            let identities = storage.identities(Some(account.id))?;
            let mut own: Vec<String> = identities
                .iter()
                .map(|identity| identity.address.as_str().to_lowercase())
                .collect();
            own.push(account.address.as_str().to_lowercase());
            // A message in Sent with an unknown author could be a copy
            // from a retired alias or someone else's mail moved there.
            // Neither its From nor its recipients are safe reply targets.
            let author = writer(identities, summary.from.as_ref());
            let ambiguous = author.is_none()
                && summary.from.is_some()
                && storage
                    .mailbox(summary.mailbox)?
                    .is_some_and(|folder| folder.mailbox.role == MailboxRole::Sent);
            let identity = if ambiguous && request.identity.is_none() {
                None
            } else if request.identity.is_some() {
                Some(choose_identity(&mut storage, &account, request.identity)?)
            } else {
                // Keep the writer's address on forwards as well as replies.
                let sent_as = author.filter(|_| answers_recipients(&summary, &body.reply_to, &own));
                let known = match sent_as {
                    Some(identity) => Some(identity),
                    None => addressed_identity(&storage, account.id, &summary)?,
                };
                Some(match known {
                    Some(identity) => identity,
                    None => choose_identity(&mut storage, &account, None)?,
                })
            };
            let override_identity = request
                .signature_identity
                .filter(|id| identity.as_ref().is_none_or(|chosen| *id != chosen.id))
                .map(|id| storage.identity(id)?.ok_or(Error::IdentityNotFound(id)))
                .transpose()?;
            let signer = override_identity.as_ref().or(identity.as_ref());
            let signature = signer
                .map(|signer| {
                    (
                        text_signature(&signer.signature),
                        html_signature(&signer.signature, signer.signature_html.as_deref()),
                        signer.signature_position,
                    )
                })
                .unwrap_or_default();
            (summary, account, identity, own, ambiguous, signature)
        };

        let style = &request.style;
        let original = Original {
            from: summary.from.as_ref(),
            to: &summary.to,
            cc: &summary.cc,
            subject: &summary.subject,
            date: summary.date,
        };
        let text = body.text.as_deref().unwrap_or_default();
        let safe_html = body
            .html
            .as_deref()
            .map(|html| sanitize::clean(html, Remote::Strip).html);
        let html_source = || {
            safe_html.as_deref().map_or_else(
                || std::borrow::Cow::Owned(format!("<pre>{}</pre>", quote::escape(text))),
                std::borrow::Cow::Borrowed,
            )
        };

        let (to, cc, subject, quoted, attachments, reply_of, forward_of) = match request.kind {
            QuoteKind::Reply | QuoteKind::ReplyAll => {
                let (to, cc) = if ambiguous {
                    (Vec::new(), Vec::new())
                } else {
                    recipients(
                        request.kind == QuoteKind::ReplyAll,
                        &summary,
                        &body.reply_to,
                        &own,
                    )
                };
                let attribution =
                    quote::expand(&style.attribution, &original, style.utc_offset_minutes);
                let quoted = format!("{attribution}\n{}", quote::quote_text(text));
                let html = quote::quote_html(&attribution, &html_source());
                // The images the quote shows are the answer's too. One that
                // is only marked inline is not: nothing in the answer names
                // it, so it would go out as an attached file.
                let shown = safe_html
                    .as_deref()
                    .map(parse::cid_references)
                    .unwrap_or_default();
                let attachments = carried(
                    message,
                    body.attachments.iter().filter(|file| {
                        file.content_id.as_deref().is_some_and(|id| {
                            shown.iter().any(|name| name.eq_ignore_ascii_case(id))
                        })
                    }),
                );
                (
                    to,
                    cc,
                    quote::reply_subject(&summary.subject),
                    Some((quoted, html)),
                    attachments,
                    Some(message),
                    None,
                )
            }
            QuoteKind::ForwardInline => (
                Vec::new(),
                Vec::new(),
                quote::forward_subject(&summary.subject),
                Some((
                    quote::forward_text(style, &original, text),
                    quote::forward_html(style, &original, &html_source()),
                )),
                carried(message, body.attachments.iter().chain(&body.calendars)),
                None,
                Some(message),
            ),
            QuoteKind::ForwardAttachment => (
                Vec::new(),
                Vec::new(),
                quote::forward_subject(&summary.subject),
                None,
                vec![NewAttachment {
                    name: quote::attachment_name(&summary.subject),
                    mime_type: "message/rfc822".to_owned(),
                    content_id: None,
                    content: AttachmentContent::Message(message),
                }],
                None,
                Some(message),
            ),
        };
        // For a client that changes the sender once the original is gone.
        let unsigned = quoted
            .as_ref()
            .filter(|_| text_signature.is_some() || html_signature.is_some())
            .map(|(text, html)| QuotedBody {
                text: quote::arrange_text(text, None, position),
                html: quote::arrange_html(html, None, position),
            });
        let (text, html) = match quoted {
            Some((text, html)) => (
                Some(quote::arrange_text(
                    &text,
                    text_signature.as_deref(),
                    position,
                )),
                Some(quote::arrange_html(
                    &html,
                    html_signature.as_deref(),
                    position,
                )),
            ),
            None => (
                text_signature.map(|signature| format!("\n\n{signature}")),
                None,
            ),
        };
        let draft = Draft {
            compose: request.compose,
            account: account.id,
            expected_mailbox: Some(account.mailbox_fingerprint()),
            identity: identity.as_ref().map(|writer| writer.id),
            // An unresolved author must not silently become the default.
            expected_sender: identity
                .map(|writer| writer.address.to_string())
                .or_else(|| summary.from.as_ref().map(|from| from.address.clone())),
            to,
            cc,
            bcc: Vec::new(),
            subject,
            text,
            html,
            attachments,
            reply_of,
            forward_of,
            request_receipt: false,
            protection: None,
            dsn: None,
            require_tls: false,
            priority: None,
            sensitivity: None,
            reply_to: None,
            headers: Vec::new(),
            invitation: None,
            deliver_by: None,
        };
        Ok((draft, unsigned))
    }
}

fn is_own(own: &[String], person: &Correspondent) -> bool {
    own.iter()
        .any(|address| same_address(address, &person.address))
}

/// Whether an answer goes to the people the message went to: the account
/// sent it to others, and its `Reply-To` says where they answer, not where
/// the account does. A message only to the account itself is what a web form
/// sends, whose `Reply-To` names the visitor.
fn answers_recipients(
    summary: &MessageSummary,
    reply_to: &[Correspondent],
    own: &[String],
) -> bool {
    summary.from.as_ref().is_some_and(|from| is_own(own, from))
        && (reply_to.is_empty()
            || summary
                .to
                .iter()
                .chain(&summary.cc)
                .any(|person| !is_own(own, person)))
}

/// The identity that wrote a message `from` someone. Two may share an
/// address: the name tells them apart, else the default is taken.
fn writer(identities: Vec<Identity>, from: Option<&Correspondent>) -> Option<Identity> {
    let from = from?;
    let name = from.name.as_deref().unwrap_or("");
    identities
        .into_iter()
        .filter(|identity| same_address(identity.address.as_str(), &from.address))
        .min_by_key(|identity| (identity.name != name, !identity.is_default))
}

/// The people an answer goes to (`to`) and, for everyone, the others the
/// message went to (`cc`), none of them the account itself. An answer
/// goes to the `Reply-To` addresses, else the sender, or to those the
/// account sent the message to (see [`answers_recipients`]).
fn recipients(
    everyone: bool,
    summary: &MessageSummary,
    reply_to: &[Correspondent],
    own: &[String],
) -> (Vec<Correspondent>, Vec<Correspondent>) {
    let is_own = |person: &Correspondent| is_own(own, person);
    let to_recipients = answers_recipients(summary, reply_to, own);
    let mut to: Vec<Correspondent> = if to_recipients {
        summary.to.clone()
    } else if !reply_to.is_empty() {
        reply_to.to_vec()
    } else {
        summary.from.iter().cloned().collect()
    };
    let mut cc = Vec::new();
    if everyone {
        let others: Vec<&Correspondent> = if to_recipients {
            summary.cc.iter().collect()
        } else {
            summary.to.iter().chain(&summary.cc).collect()
        };
        for person in others {
            let known = |list: &[Correspondent]| {
                list.iter()
                    .any(|seen| seen.address.eq_ignore_ascii_case(&person.address))
            };
            if !is_own(person) && !known(&to) && !known(&cc) {
                cc.push(person.clone());
            }
        }
        // The account's own address stays only when nobody else is left.
        let others: Vec<Correspondent> = to
            .iter()
            .filter(|person| !is_own(person))
            .cloned()
            .collect();
        if !others.is_empty() {
            to = others;
        }
    }
    (to, cc)
}

/// `files` of the message as attachments the engine fetches when the draft
/// is sent. Only a file shown in the body keeps its content id: many
/// programs give one to ordinary attachments too.
fn carried<'a>(
    message: fluxmail_proto::MessageId,
    files: impl Iterator<Item = &'a Attachment>,
) -> Vec<NewAttachment> {
    files
        .map(|file| NewAttachment {
            name: file.name.clone().unwrap_or_else(|| "attachment".to_owned()),
            mime_type: file.mime_type.clone(),
            content_id: file.content_id.clone().filter(|_| file.inline),
            content: AttachmentContent::Part {
                message,
                part: file.part.clone(),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests;
