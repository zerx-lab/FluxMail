//! Answering and forwarding: the draft that quotes a stored message.
//!
//! The draft is a starting point, nothing is saved: the person edits it
//! and sends it back as [`Command::SendMessage`](fluxmail_proto::Command::SendMessage)
//! or keeps it as a draft. Its `reply_of` or `forward_of` makes the
//! threading headers and the answered or forwarded flag follow when it is
//! sent.

use fluxmail_proto::{
    Account, Attachment, AttachmentContent, Correspondent, Draft, Identity, MessageSummary,
    NewAttachment, QuoteKind, QuoteRequest,
};

use super::Engine;
use super::outgoing::{choose_identity, configured, html_signature, text_signature};
use crate::Error;
use crate::compose::quote::{self, Original};
use crate::sanitize::{self, Remote};

impl Engine {
    /// A draft that answers or forwards the message as `request` asks.
    pub(super) fn quoted_draft(&self, request: &QuoteRequest) -> Result<Draft, Error> {
        let message = request.message;
        let (summary, account, identity, own, (text_signature, html_signature, position)) = {
            let mut storage = self.shared.lock()?;
            let summary = storage
                .summaries(&[message])?
                .into_iter()
                .next()
                .ok_or(Error::MessageNotFound(message))?;
            let account = configured(&*storage, summary.account)?;
            let identity = if request.identity.is_some() {
                choose_identity(&mut storage, &account, request.identity)?
            } else {
                match addressed_identity(&mut storage, &account, &summary)? {
                    Some(identity) => identity,
                    None => choose_identity(&mut storage, &account, None)?,
                }
            };
            let mut own: Vec<String> = storage
                .identities(Some(account.id))?
                .into_iter()
                .map(|identity| identity.address.as_str().to_lowercase())
                .collect();
            own.push(account.address.as_str().to_lowercase());
            let override_identity = request
                .signature_identity
                .filter(|id| *id != identity.id)
                .map(|id| storage.identity(id)?.ok_or(Error::IdentityNotFound(id)))
                .transpose()?;
            let signer = override_identity.as_ref().unwrap_or(&identity);
            let signature = (
                text_signature(&signer.signature),
                html_signature(&signer.signature, signer.signature_html.as_deref()),
                signer.signature_position,
            );
            (summary, account, identity, own, signature)
        };
        let body = self.message_body(message)?;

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

        let (to, cc, subject, text, html, attachments, reply_of, forward_of) = match request.kind {
            QuoteKind::Reply | QuoteKind::ReplyAll => {
                let (to, cc) = recipients(
                    request.kind == QuoteKind::ReplyAll,
                    &summary,
                    &body.reply_to,
                    &own,
                );
                let attribution =
                    quote::expand(&style.attribution, &original, style.utc_offset_minutes);
                let quoted = format!("{attribution}\n{}", quote::quote_text(text));
                let html = quote::arrange_html(
                    &quote::quote_html(&attribution, &html_source()),
                    html_signature.as_deref(),
                    position,
                );
                // The quote's inline images are the answer's too.
                let attachments = if safe_html.is_some() {
                    carried(message, body.attachments.iter().filter(|file| file.inline))
                } else {
                    Vec::new()
                };
                (
                    to,
                    cc,
                    quote::reply_subject(&summary.subject),
                    Some(quote::arrange_text(
                        &quoted,
                        text_signature.as_deref(),
                        position,
                    )),
                    Some(html),
                    attachments,
                    Some(message),
                    None,
                )
            }
            QuoteKind::ForwardInline => {
                let html = quote::arrange_html(
                    &quote::forward_html(style, &original, &html_source()),
                    html_signature.as_deref(),
                    position,
                );
                (
                    Vec::new(),
                    Vec::new(),
                    quote::forward_subject(&summary.subject),
                    Some(quote::arrange_text(
                        &quote::forward_text(style, &original, text),
                        text_signature.as_deref(),
                        position,
                    )),
                    Some(html),
                    carried(message, body.attachments.iter()),
                    None,
                    Some(message),
                )
            }
            QuoteKind::ForwardAttachment => (
                Vec::new(),
                Vec::new(),
                quote::forward_subject(&summary.subject),
                text_signature.map(|signature| format!("\n\n{signature}")),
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
        Ok(Draft {
            compose: request.compose,
            account: account.id,
            identity: Some(identity.id),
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
        })
    }
}

/// The identity of `account` that one of the message's recipients is: the
/// answer goes out as the address the message was written to.
fn addressed_identity(
    storage: &mut crate::shared::Locked<'_>,
    account: &Account,
    summary: &MessageSummary,
) -> Result<Option<Identity>, Error> {
    // A message the account sent was written to others: it answers as the
    // default identity.
    let identities = storage.identities(Some(account.id))?;
    Ok(summary
        .to
        .iter()
        .chain(&summary.cc)
        .find_map(|recipient| {
            identities.iter().find(|identity| {
                identity
                    .address
                    .as_str()
                    .eq_ignore_ascii_case(recipient.address.trim())
            })
        })
        .cloned())
}

/// The people an answer goes to (`to`) and, for everyone, the others the
/// message went to (`cc`), none of them the account itself. An answer
/// goes to the `Reply-To` addresses, else the sender; to the recipients of
/// a message the account sent itself.
fn recipients(
    everyone: bool,
    summary: &MessageSummary,
    reply_to: &[Correspondent],
    own: &[String],
) -> (Vec<Correspondent>, Vec<Correspondent>) {
    let is_own = |person: &Correspondent| {
        own.iter()
            .any(|address| address.eq_ignore_ascii_case(person.address.trim()))
    };
    let sent_by_account = summary.from.as_ref().is_some_and(is_own);
    let mut to: Vec<Correspondent> = if !reply_to.is_empty() {
        reply_to.to_vec()
    } else if sent_by_account {
        summary.to.clone()
    } else {
        summary.from.iter().cloned().collect()
    };
    let mut cc = Vec::new();
    if everyone {
        let others: Vec<&Correspondent> = if sent_by_account && reply_to.is_empty() {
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
/// is sent.
fn carried<'a>(
    message: fluxmail_proto::MessageId,
    files: impl Iterator<Item = &'a Attachment>,
) -> Vec<NewAttachment> {
    files
        .map(|file| NewAttachment {
            name: file.name.clone().unwrap_or_else(|| "attachment".to_owned()),
            mime_type: file.mime_type.clone(),
            content_id: file.content_id.clone(),
            content: AttachmentContent::Part {
                message,
                part: file.part.clone(),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests;
