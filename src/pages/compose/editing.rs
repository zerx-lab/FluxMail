//! Taking up again a message written here: a saved draft, one waiting in the
//! outbox, or one just sent and taken back.

use std::rc::Rc;

use fluxmail_proto::{Draft, DraftSource, EditableDraft, MessageId, OutboxId, OutboxKind};
use nsh_core::prelude::*;

use super::{
    AttachedFile, AttachmentOrigin, ComposeFields, ComposeSession, ComposeTabCache,
    options::DeliveryChoice,
};
use crate::{
    nav::{ComposeRequest, EditedDraft, Nav},
    store::{Message, Store, UndoSend, next_compose_id},
    ui::RichDocSession,
};

/// Opens the saved draft `id` in a composer that replaces it.
pub(crate) fn edit_draft(store: Store, nav: Nav, id: MessageId) {
    let resume = move || nav.focus_composer(|compose| store.edits_draft(compose, id));
    if resume() {
        return;
    }
    store.run_operation(async move {
        let result = taken_apart(store, DraftSource::Message(id), false).await;
        // Two requests can have started while the same draft was loading.
        if resume() {
            return;
        }
        match result {
            Ok(edited) => open_edited(store, nav, edited),
            Err(error) => store.report("compose.edit.failed", error),
        }
    });
}

/// Register the editor before loading it. A later save changes the message
/// ID it owns, so remounting must not adopt the original ID again.
fn open_edited(store: Store, nav: Nav, edited: Rc<EditedDraft>) {
    let compose = next_compose_id();
    // Once TakeBackOutgoing succeeded, this editor can be the only copy.
    // Keep all of its contents, but never replace a different mailbox's draft.
    if store.sender_epoch(edited.draft.account) == edited.mailbox {
        store.adopt_draft(compose, edited.replaces);
    }
    nav.open_compose_as(compose, ComposeRequest::Edit(edited));
}

/// Moves the message `id` from the outbox into a composer, once it is certain
/// that it does not go out. `leave` closes what covers the composer.
pub(crate) async fn edit_outgoing(
    store: Store,
    nav: Nav,
    id: OutboxId,
    leave: impl FnOnce(),
) -> Result<(), Message> {
    // A save can still be waiting for the server while the writer has
    // continued typing. Leave that save in place and resume their editor.
    if let Some(save) = untracked(|| store.outbox())
        .into_iter()
        .find(|item| item.id == id && item.kind == OutboxKind::SaveDraft)
        && nav.focus_composer(|compose| compose == save.compose)
    {
        leave();
        return Ok(());
    }
    let edited = taken_apart(store, DraftSource::Outbox(id), true).await?;
    store.take_back_outgoing(id).await?;
    batch(|| {
        leave();
        open_edited(store, nav, edited);
    });
    Ok(())
}

/// Refuses what a composer could not show whole: nothing is opened, and the
/// message stays where it is.
async fn taken_apart(
    store: Store,
    source: DraftSource,
    unsaved: bool,
) -> Result<Rc<EditedDraft>, Message> {
    let current = store.draft_read();
    let EditableDraft {
        mut draft,
        text,
        html,
        replaces,
        unsigned,
        schedule,
    } = store.editable_draft(source).await?;
    current(&draft)?;
    store.keep_edited_schedule(draft.compose, schedule);
    if html
        .as_deref()
        .is_some_and(|html| !RichDocSession::holds(html))
    {
        return Err(Message::Label("compose.edit.format"));
    }
    let senders = store.compose_senders().await?;
    current(&draft)?;
    let Some(sender) = senders
        .iter()
        .find(|sender| sender.account == draft.account && Some(sender.identity) == draft.identity)
    else {
        return Err(Message::Label("compose.no_sender"));
    };
    draft
        .expected_sender
        .get_or_insert_with(|| sender.address.to_string());
    let files = std::mem::take(&mut draft.attachments);
    let unsigned = unsigned.map(|quote| {
        Rc::new(Draft {
            text: Some(quote.text),
            html: Some(quote.html),
            ..draft.clone()
        })
    });
    Ok(Rc::new(EditedDraft {
        mailbox: sender.mailbox,
        draft: Rc::new(draft),
        source: crate::nav::ReviewSource::Letter,
        unsigned,
        files,
        text,
        html,
        replaces,
        unsaved,
    }))
}

/// Fills in what the quote of `edited`, which `fields` were made from, does
/// not carry.
pub(super) fn resume(store: Store, fields: &ComposeFields, edited: &EditedDraft) {
    let draft = &edited.draft;
    fields.schedule.set(store.edited_schedule(draft.compose));
    fields
        .rich_doc
        .load_template_body(Some(&edited.text), edited.html.as_deref());
    let quote = draft.html.as_deref().unwrap_or_default();
    let mut next_id = 1_u64;
    let files: Vec<_> = edited
        .files
        .iter()
        .map(|file| {
            let id = next_id;
            next_id = next_id.wrapping_add(1);
            // An image the quote shows goes with the quote.
            let quoted = file
                .content_id
                .as_ref()
                .is_some_and(|content| quote.contains(&format!("cid:{content}")));
            AttachedFile {
                id,
                origin: if quoted {
                    AttachmentOrigin::Reply
                } else {
                    AttachmentOrigin::Added
                },
                attachment: file.clone(),
                lease: None,
                source_address: None,
            }
        })
        .collect();
    fields.attachments.set(files);
    fields.next_attachment_id.with(|next| *next = next_id);
    fields.priority.set(draft.priority);
    fields.request_receipt.set(draft.request_receipt);
    fields.protection_chosen.set(draft.protection.is_some());
    fields.delivery.set(DeliveryChoice::of(draft));
}

/// Offers to take back the message `session` just sent. Undo brings back the
/// composer as it was, once the message is known not to go out.
pub(super) fn offer_undo(store: Store, nav: Nav, cache: ComposeTabCache, session: &ComposeSession) {
    let sent = session.compose;
    // The editor may be away, behind another tab.
    let Some(snapshot) = session
        .capture_snapshot()
        .map(Rc::new)
        .or_else(|| cache.get(sent.0))
    else {
        return;
    };
    let request = session.request.borrow().clone();
    store
        .notifications()
        .offer_undo(nsh_core::t!("compose.undo.sent"), move || {
            let snapshot = Rc::clone(&snapshot);
            let request = request.clone();
            store.run_operation(async move {
                match store.undo_send(snapshot.sender.account, sent).await {
                    Ok(UndoSend::TakenBack) => {}
                    Ok(UndoSend::InOutbox) => return,
                    Err(error) => {
                        store.report("compose.undo.failed", error);
                        return;
                    }
                }
                let next = next_compose_id();
                if store.sender_current(&snapshot.sender) {
                    store.pass_draft_on(sent, next);
                }
                snapshot.dirty.set(true);
                batch(|| {
                    nav.open_compose_as(next, request);
                    cache.open(next.0);
                    cache.save(next.0, snapshot);
                });
            });
        });
}
