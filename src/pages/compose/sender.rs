//! A delegated mailbox can have the same From address and identity as
//! the last one. Only an explicit pick can move an existing draft to it.

use std::{collections::BTreeSet, rc::Rc};

use fluxmail_proto::{AttachmentContent, Draft, MessageId, QuotedBody, ServerSettings};
use nsh_core::prelude::*;

use super::AttachedFile;
use crate::{
    mail_security::clean_invisible_text,
    store::{ComposeSender, Message, Store},
    ui,
};

const CHANGED: Message = Message::Label("compose.mailbox.changed");

/// Keep server-supplied ids on their own line and out of the message.
/// Never show the login name, service URL or authentication details.
fn mailbox(settings: &ServerSettings) -> Option<String> {
    match settings {
        ServerSettings::Graph(server) => server
            .mailbox
            .as_ref()
            .map(|address| nsh_core::t!("compose.mailbox.shared", address = address.as_str())),
        ServerSettings::Jmap(server) => Some(match &server.account_id {
            Some(id) => {
                let id = clean_invisible_text(id).replace(char::is_control, " ");
                nsh_core::t!("compose.mailbox.jmap", id = id)
            }
            None => nsh_core::t!("compose.mailbox.primary"),
        }),
        _ => None,
    }
}

/// What of a draft leans on stored messages.
#[derive(Clone, Copy)]
pub(super) struct Links {
    pub(super) quote: Signal<Option<Rc<Draft>>>,
    pub(super) unsigned: Signal<Option<Rc<QuotedBody>>>,
    pub(super) sealed: Signal<bool>,
    pub(super) files: Signal<Vec<AttachedFile>>,
    /// Whether a quote whose original cannot be read counts as encrypted.
    pub(super) doubts: bool,
}

/// The stored message the engine reads this file from when the draft is
/// saved or sent; staged files and typed bytes need none.
fn stored_in(file: &AttachedFile) -> Option<MessageId> {
    match &file.attachment.content {
        AttachmentContent::Part { message, .. } | AttachmentContent::Message(message) => {
            Some(*message)
        }
        AttachmentContent::Bytes(_) | AttachmentContent::Staged { .. } => None,
    }
}

/// Which of the messages the draft leans on are no longer stored: another
/// mailbox took their place.
async fn missing(store: Store, links: Links) -> Result<BTreeSet<MessageId>, Message> {
    let mut wanted: BTreeSet<_> = links
        .files
        .with_untracked(|files| files.iter().filter_map(stored_in).collect());
    links.quote.with_untracked(|quote| {
        if let Some(draft) = quote {
            wanted.extend(draft.reply_of.into_iter().chain(draft.forward_of));
        }
    });
    let mut gone = BTreeSet::new();
    for message in wanted {
        match store.message_summary(message).await {
            Ok(_) => {}
            Err(Message::NotFound) => {
                gone.insert(message);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(gone)
}

/// Lets go of the messages `gone`: the quoted text stays, without the last
/// sender's signature, but it answers nothing any more, and the files read
/// from them leave the draft.
pub(super) fn let_go(links: Links, next: &ComposeSender, gone: &BTreeSet<MessageId>) {
    let lost = |message: Option<MessageId>| message.is_some_and(|id| gone.contains(&id));
    let Links { quote, files, .. } = links;
    if quote.with_untracked(|quote| {
        quote
            .as_ref()
            .is_some_and(|draft| lost(draft.reply_of) || lost(draft.forward_of))
    }) {
        let unsigned = links.unsigned.get_untracked();
        quote.update(|quote| {
            if let Some(draft) = quote {
                let draft = Rc::make_mut(draft);
                draft.reply_of = draft.reply_of.filter(|id| !gone.contains(id));
                draft.forward_of = draft.forward_of.filter(|id| !gone.contains(id));
                draft.account = next.account;
                draft.identity = Some(next.identity);
                draft.expected_sender = Some(next.address.to_string());
                if let Some(body) = unsigned {
                    draft.text = Some(body.text.clone());
                    draft.html = Some(body.html.clone());
                }
                // Nothing can be asked about the original from here on.
                if links.doubts && (draft.text.is_some() || draft.html.is_some()) {
                    links.sealed.set(true);
                }
            }
        });
    }
    if files.with_untracked(|files| files.iter().any(|file| lost(stored_in(file)))) {
        files.update(|files| files.retain(|file| !lost(stored_in(file))));
    }
}

async fn confirm(
    store: Store,
    next: &ComposeSender,
    links: Links,
    sources: Option<&str>,
) -> Result<Option<BTreeSet<MessageId>>, Message> {
    if !store.sender_current(next) {
        return Err(CHANGED);
    }
    let gone = missing(store, links).await?;
    let account = store
        .accounts()
        .into_iter()
        .find(|a| a.id == next.account)
        .ok_or(CHANGED)?;
    let mut lines = vec![nsh_core::t!(
        "compose.mailbox.target",
        sender = next.address.clone(),
        account = account.address.as_str()
    )];
    if let Some(name) = account.settings.as_ref().and_then(mailbox) {
        lines.push(name);
    }
    let (kept, dropped) = links.files.with_untracked(|files| {
        let dropped = files
            .iter()
            .filter(|file| stored_in(file).is_some_and(|id| gone.contains(&id)))
            .map(|file| clean_invisible_text(&file.attachment.name).replace(char::is_control, " "))
            .collect::<Vec<_>>();
        (files.len() - dropped.len(), dropped)
    });
    lines.push(nsh_core::t!("compose.mailbox.preserve", count = kept));
    if links.quote.with_untracked(|quote| {
        quote.as_ref().is_some_and(|draft| {
            draft
                .reply_of
                .or(draft.forward_of)
                .is_some_and(|id| gone.contains(&id))
        })
    }) {
        lines.push(nsh_core::t!("compose.mailbox.unlinked"));
    }
    if !dropped.is_empty() {
        lines.push(nsh_core::t!(
            "compose.mailbox.dropped",
            files = dropped.join("\n")
        ));
    }
    if let Some(sources) = sources {
        lines.push(nsh_core::t!("compose.mailbox.sources", sources = sources));
    }
    if !ui::confirm_text(
        nsh_core::t!("compose.mailbox.title"),
        lines.join("\n"),
        "compose.mailbox.use",
    )
    .await?
    {
        return Ok(None);
    }
    // The confirmation may have outlived either the mailbox or the alias.
    if !store.compose_senders().await?.contains(next) {
        return Err(CHANGED);
    }
    Ok(Some(gone))
}

/// Asks to move the draft to `next`. `Some` is a yes, with the messages the
/// draft has to [`let_go`] of.
pub(super) async fn rebind(
    store: Store,
    next: &ComposeSender,
    links: Links,
    sources: Option<&str>,
) -> Option<BTreeSet<MessageId>> {
    confirm(store, next, links, sources)
        .await
        .unwrap_or_else(|error| {
            store.report("compose.sender_refresh_failed", error);
            None
        })
}
