//! Attachments belong to one editor session. A catalog transfer commits as
//! one edit; local file reads can finish while their desktop tab is hidden.
mod receipts;

use std::{
    cell::Cell,
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    path::Path,
    rc::Rc,
};

use fluxmail_proto::{
    ATTACHMENT_CHUNK_BYTES, Attachment, AttachmentContent, AttachmentLocation, AttachmentRef,
    Bytes, MessageId, NewAttachment, PartId, Query, Response,
};
use nsh_core::{element::blocking, prelude::*};

use super::{
    AttachedFile, AttachmentOrigin, ComposeFields, ComposeSession, FileProblem, Issue,
    attachment_size,
};
use crate::{
    attachment_actions::AttachmentActions,
    attachment_security::PolicyDecision,
    attachment_transfer::{ImportTarget, Imported, inspect, inspect_staged},
    extensions::Extensions,
    nav::{ComposeRequest, Tab},
    picked_file::PickedFile,
    store::{ComposeSender, StagedFile, Store},
    ui,
};

/// An in-memory optimization for small local files, not a sending limit.
const INLINE_BYTES: usize = 256 * 1024;

/// What an attachment import produced: a file to attach, or what went wrong.
pub(super) type ImportOutcome = Result<(NewAttachment, Option<StagedFile>), FileProblem>;

pub(super) fn source(file: &NewAttachment) -> Option<&AttachmentRef> {
    match &file.content {
        AttachmentContent::Staged { source, .. } => source.as_ref(),
        _ => None,
    }
}

// Forwarded parts don't carry a catalog generation. The same part must not
// be added again, even if the index has been refreshed since it was quoted.
fn existing_part(file: &NewAttachment) -> Option<(MessageId, PartId)> {
    match &file.content {
        AttachmentContent::Part { message, part } => Some((*message, part.clone())),
        _ => source(file).map(|source| (source.message, source.part.clone())),
    }
}

/// The name a file goes by in the preview. One that came out of a protected
/// message keeps its mark: its preview leaves nothing on the disk.
fn preview_part(file: &AttachedFile) -> PartId {
    let from = match &file.attachment.content {
        AttachmentContent::Part { part, .. } => Some(part),
        AttachmentContent::Staged {
            source: Some(source),
            ..
        } => Some(&source.part),
        AttachmentContent::Staged {
            copied_from: Some((_, part)),
            ..
        } => part.as_ref(),
        _ => None,
    };
    let mark = match from {
        Some(part) if part.0.starts_with("secure:") => "secure:",
        _ => "",
    };
    PartId(format!("{mark}draft:{}", file.id))
}

/// Previews, opens and saves the files of this editor as they are now.
pub(super) fn previews(store: Store, files: Signal<Vec<AttachedFile>>) -> AttachmentActions {
    AttachmentActions::for_draft(store, move |part| {
        files.with_untracked(|files| {
            files
                .iter()
                .find(|file| preview_part(file) == *part)
                .map(|file| file.attachment.content.clone())
        })
    })
}

/// Opens the preview at one file, with the others to page through.
pub(super) fn preview(actions: AttachmentActions, files: Signal<Vec<AttachedFile>>, id: u64) {
    let opened = files.with_untracked(|files| {
        let index = files.iter().position(|file| file.id == id)?;
        let shown: Rc<[Attachment]> = files
            .iter()
            .map(|file| Attachment {
                part: preview_part(file),
                name: Some(file.attachment.name.clone()),
                mime_type: file.attachment.mime_type.clone(),
                size: attachment_size(&file.attachment).unwrap_or(0),
                content_id: file.attachment.content_id.clone(),
                inline: file.attachment.content_id.is_some(),
                location: AttachmentLocation::LocalMessage,
            })
            .collect();
        Some((shown, index))
    });
    if let Some((shown, index)) = opened {
        // The files are not those of a stored message.
        actions.preview(MessageId::new(0), shown, index);
    }
}

fn next_id(next: Stored<u64>) -> u64 {
    next.with(|n| {
        let id = *n;
        *n = n.wrapping_add(1);
        id
    })
}

fn add_catalog(
    attachments: Signal<Vec<AttachedFile>>,
    next: Stored<u64>,
    files: impl IntoIterator<Item = Imported>,
) {
    attachments.update(|list| {
        list.extend(files.into_iter().map(|item| AttachedFile {
            id: next_id(next),
            origin: AttachmentOrigin::Added,
            attachment: item.file,
            lease: Some(item.lease),
            source_address: Some(item.source_address),
        }));
    });
}

/// Take the handoff only after sender validation and actual editor creation.
/// Until then leaving and returning to a tab must still retry the handoff.
pub(super) fn receive_handoff(session: &ComposeSession, fields: &ComposeFields) {
    let files = match &*session.request.borrow() {
        ComposeRequest::WithAttachments { files, .. } => Some(Rc::clone(files)),
        _ => None,
    };
    if let Some(files) = files {
        session.request.replace(ComposeRequest::New);
        add_catalog(
            fields.attachments,
            fields.next_attachment_id,
            files.iter().cloned(),
        );
        if let Some(nav) = session.cache.and_then(|cache| cache.nav) {
            nav.finish_attachment_handoff(session.compose.0);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Catalog {
    All,
    Receipts,
}

pub(super) fn picker(
    open: Signal<Option<Catalog>>,
    session: &ComposeSession,
    fields: &ComposeFields,
    // The leave to send unchecked files, which was not about these.
    send_uninspected: Signal<bool>,
    receipts: Option<receipts::Sources>,
) -> impl IntoElement + use<> {
    let (cache, id) = (session.cache, session.compose.0);
    let (importing, busy) = (session.importing, session.busy);
    let (dirty, saved, issue) = (session.dirty, session.saved_notice, session.issue);
    let (sender, attachments, next) =
        (fields.sender, fields.attachments, fields.next_attachment_id);
    // Unlike local reads, a modal import is canceled on editor teardown.
    // Its busy flag belongs to the longer-lived session, so release it too.
    effect(move || {
        cleanup(move || {
            if open.try_get().flatten().is_some() {
                importing.try_set(false);
            }
        });
    });
    dynamic(move || {
        let source = open.get()?;
        let expected = stored(sender.get_untracked());
        let existing = stored(attachments.with_untracked(|list| {
            list.iter()
                .filter_map(|f| existing_part(&f.attachment))
                .collect()
        }));
        let accepted = stored(false);
        let accept: Rc<dyn Fn(Vec<Imported>) -> bool> = Rc::new(move |files| {
            if files.is_empty()
                || open.try_get().flatten() != Some(source)
                || !importing.get_untracked()
                || busy.get_untracked()
                || expected
                    .try_with(|expected| sender.with_untracked(|current| current == expected))
                    != Some(true)
                || cache.is_some_and(|cache| {
                    !cache.is_active(id)
                        || !cache.is_open(id)
                        || cache.nav.is_some_and(|nav| {
                            untracked(|| {
                                if cache.mobile {
                                    nav.mobile_composer_id() != Some(id) || nav.composer_suspended()
                                } else {
                                    nav.active() != Tab::Compose(id)
                                }
                            })
                        })
                })
                || accepted.with(|done| std::mem::replace(done, true))
            {
                return false;
            }
            batch(|| {
                add_catalog(attachments, next, files);
                dirty.set(true);
                saved.set(false);
                issue.set(None);
                send_uninspected.set(false);
            });
            true
        });
        let close: Rc<dyn Fn()> = Rc::new(move || {
            // A late completion from a disposed picker cannot close a later
            // picker (or clear its import lock) in the same editor.
            if expected.try_with(|_| ()).is_some() {
                batch(|| {
                    open.try_set(None);
                    importing.try_set(false);
                });
            }
        });
        let target = ImportTarget {
            sender: expected,
            existing,
            check: None,
            accept: stored(accept),
            close: stored(close),
        };
        Some(match source {
            Catalog::All => super::super::attachment_picker(target).into_element(),
            Catalog::Receipts => receipts::picker(target, receipts?).into_element(),
        })
    })
}

pub(super) fn source_summary(files: &[AttachedFile]) -> Option<String> {
    let mut counts = BTreeMap::new();
    for address in files.iter().filter_map(|f| f.source_address.as_ref()) {
        *counts.entry(address.as_str()).or_insert(0_usize) += 1;
    }
    (!counts.is_empty()).then(|| {
        counts
            .into_iter()
            .map(|(address, count)| {
                nsh_core::t!(
                    "compose.files.source_count",
                    address = address,
                    count = count
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    })
}

pub(super) async fn confirm_sender(store: Store, next: &ComposeSender, sources: String) -> bool {
    match ui::confirm_text(
        nsh_core::t!("compose.files.switch_title"),
        nsh_core::t!(
            "compose.files.switch_detail",
            sources = sources,
            sender = next.address.clone()
        ),
        "compose.files.switch",
    )
    .await
    {
        Ok(answer) => answer,
        Err(error) => {
            store.report("compose.sender_refresh_failed", error);
            false
        }
    }
}

fn read_snapshot(mut reader: impl Read, length: u64) -> io::Result<Vec<u8>> {
    let len = usize::try_from(length).map_err(io::Error::other)?;
    let mut bytes = Vec::new();
    // Small files and legacy backends still need a complete snapshot.
    // Never initialize a file-sized buffer on the strength of metadata: an
    // empty or truncated source can still advertise a huge original length.
    bytes
        .try_reserve_exact(len.min(INLINE_BYTES))
        .map_err(io::Error::other)?;
    if reader.by_ref().take(length).read_to_end(&mut bytes)? != len {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    // One byte more detects growth without chasing a stream or a growing file.
    if reader.read(&mut [0])? != 0 {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok(bytes)
}

#[derive(Debug)]
enum LocalRead {
    Snapshot(Vec<u8>),
    Stream(File, u64),
}

fn read_local(path: &Path, streaming: bool) -> io::Result<LocalRead> {
    // Opening a FIFO can block even before the first read. Check the path
    // first, but only trust the open handle for file type, size and contents.
    if !path.metadata()?.is_file() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    if streaming && usize::try_from(metadata.len()).unwrap_or(usize::MAX) > INLINE_BYTES {
        return Ok(LocalRead::Stream(file, metadata.len()));
    }
    let bytes = read_snapshot(&file, metadata.len())?;
    if file.metadata()?.len() != metadata.len() {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok(LocalRead::Snapshot(bytes))
}

/// Keep the original handle across worker calls. Never read ahead of a
/// successful Append, even when the consumer cancels a slow import.
fn read_chunk(mut file: File, remaining: u64, size: u64) -> io::Result<(File, Vec<u8>)> {
    let count = usize::try_from(remaining)
        .unwrap_or(usize::MAX)
        .min(ATTACHMENT_CHUNK_BYTES);
    let mut bytes = vec![0; count];
    file.read_exact(&mut bytes)?;
    if u64::try_from(count) == Ok(remaining)
        && (file.read(&mut [0])? != 0 || file.metadata()?.len() != size)
    {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok((file, bytes))
}

async fn stage_local(
    mut file: File,
    size: u64,
    store: Store,
    name: &str,
) -> Result<StagedFile, FileProblem> {
    let failed = |_| FileProblem::StageFailed(name.to_owned().into());
    let read_failed = || FileProblem::ReadFailed(name.to_owned().into());
    let mut stage = store.begin_attachment_stage(size).await.map_err(failed)?;
    let mut offset = 0;
    while offset < size {
        let (handle, bytes) = blocking(move || read_chunk(file, size - offset, size))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(read_failed)?;
        file = handle;
        let count = u64::try_from(bytes.len()).map_err(|_| read_failed())?;
        stage.append(offset, bytes).await.map_err(failed)?;
        offset += count;
    }
    stage.finish().await.map_err(failed)
}

/// Reads a picked file and asks about one that looks unsafe. The inspectors
/// of extensions wait for the send, which runs them on every attachment.
pub(super) async fn read_import(picked: PickedFile, store: Store) -> ImportOutcome {
    let name = picked.path().file_name().and_then(|n| n.to_str());
    let name = name.map_or_else(
        || nsh_core::t!("mail.reader.attachment_unnamed"),
        str::to_owned,
    );
    let streaming = store.attachment_streaming();
    let input = picked
        .read(move |path| read_local(path, streaming))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| FileProblem::ReadFailed(name.clone().into()))?;
    let mut file = NewAttachment {
        name,
        mime_type: String::new(),
        content_id: None,
        content: AttachmentContent::Bytes(Bytes(Vec::new())),
    };
    let (verdict, lease) = match input {
        LocalRead::Snapshot(bytes) => {
            let (verdict, bytes) = inspect(&file, bytes, None).await;
            file.content = AttachmentContent::Bytes(Bytes(bytes));
            (verdict, None)
        }
        LocalRead::Stream(handle, size) => {
            let lease = stage_local(handle, size, store, &file.name).await?;
            file.content = lease.content();
            let verdict = inspect_staged(&file, store, None, std::slice::from_ref(&lease))
                .await
                .ok_or_else(|| FileProblem::ReadFailed(file.name.clone().into()))?;
            (verdict, Some(lease))
        }
    };
    match verdict.decision {
        PolicyDecision::Deny => return Err(FileProblem::Refused(file.name.into())),
        PolicyDecision::Confirm | PolicyDecision::Warn => {
            if !confirm_risk(&file.name).await {
                return Err(FileProblem::Refused(file.name.into()));
            }
        }
        PolicyDecision::Allow => {}
    }
    // Only a legacy backend can return a large unstaged snapshot.
    if let AttachmentContent::Bytes(bytes) = &mut file.content
        && bytes.0.len() > INLINE_BYTES
    {
        let lease = store
            .stage_attachment(std::mem::take(&mut bytes.0), None)
            .await
            .map_err(|_| FileProblem::StageFailed(file.name.clone().into()))?;
        file.content = lease.content();
        return Ok((file, Some(lease)));
    }
    Ok((file, lease))
}

/// Applies finished attachment imports to a mounted editor in their order,
/// and calls `file_added` after each file that was attached.
pub(super) fn apply_imports(
    outcomes: Vec<ImportOutcome>,
    attachments: Signal<Vec<AttachedFile>>,
    next: Stored<u64>,
    issue: Signal<Option<Issue>>,
    file_added: impl Fn(),
) {
    batch(|| {
        for outcome in outcomes {
            match outcome {
                Ok((attachment, lease)) => {
                    let file = AttachedFile {
                        id: next_id(next),
                        origin: AttachmentOrigin::Added,
                        attachment,
                        lease,
                        source_address: None,
                    };
                    attachments.update(|list| list.push(file));
                    file_added();
                }
                Err(problem) => issue.update(|issue| {
                    if let Some(Issue::Files(problems)) = issue {
                        problems.push(problem);
                    } else {
                        *issue = Some(Issue::Files(vec![problem]));
                    }
                }),
            }
        }
    });
}

pub(super) async fn confirm_risk(name: &str) -> bool {
    ui::confirm_text(
        nsh_core::t!("compose.files.risk_title"),
        nsh_core::t!("compose.files.risk_detail", name = name),
        "compose.files.continue",
    )
    .await
    .unwrap_or(false)
}

/// What the checks say about sending the attachments of a message.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outgoing {
    Stopped,
    Clear,
    /// The writer decides once about all the files named here.
    Risky(String),
    /// An inspector of an extension failed on the files of `names`, or gave
    /// no answer. The others found fault with those of `risky`.
    Uninspected {
        names: SharedString,
        risky: Option<String>,
    },
}

/// Runs the checks of a send on files that go out without an editor, and has
/// the writer decide about what they found.
pub(super) async fn may_send(
    files: &mut [NewAttachment],
    store: Store,
    extensions: Extensions,
) -> Result<bool, Issue> {
    let mut leases = Vec::new();
    let called_off = Cell::new(false);
    let (risky, uninspected) =
        match check_outgoing(files, store, Some(extensions), &mut leases, &called_off).await? {
            Outgoing::Stopped => return Ok(false),
            Outgoing::Clear => (None, None),
            Outgoing::Risky(names) => (Some(names), None),
            Outgoing::Uninspected { names, risky } => (risky, Some(names)),
        };
    if let Some(names) = risky
        && !confirm_risk(&names).await
    {
        return Ok(false);
    }
    let Some(names) = uninspected else {
        return Ok(true);
    };
    let accepted = ui::confirm_text(
        nsh_core::t!("compose.files.risk_title"),
        nsh_core::t!("compose.attachment_uninspected", names = names),
        "compose.attachment_send_uninspected",
    );
    Ok(accepted.await.unwrap_or(false))
}

/// Inspect immutable staged copies sequentially, never their original messages.
/// Both ordinary and scheduled sends must run the current security policy.
/// Without `inspectors` only the checks built in run.
pub(super) async fn check_outgoing(
    files: &mut [NewAttachment],
    store: Store,
    inspectors: Option<Extensions>,
    leases: &mut Vec<StagedFile>,
    called_off: &Cell<bool>,
) -> Result<Outgoing, Issue> {
    let unread = |file: &NewAttachment| {
        Issue::Files(vec![FileProblem::ReadFailed(file.name.clone().into())])
    };
    let mut risky = Vec::new();
    let mut uninspected = Vec::new();
    for file in files {
        if called_off.get() {
            return Ok(Outgoing::Stopped);
        }
        let (verdict, snapshot) = match &mut file.content {
            AttachmentContent::Bytes(bytes) => {
                // The worker borrows no editor state. Move the submission's
                // buffer out and back instead of cloning a template payload.
                let payload = std::mem::take(&mut bytes.0);
                let (verdict, payload) = inspect(file, payload, inspectors).await;
                file.content = AttachmentContent::Bytes(Bytes(payload));
                (verdict, None)
            }
            AttachmentContent::Staged { .. } => {
                let verdict = inspect_staged(file, store, inspectors, leases)
                    .await
                    .ok_or_else(|| unread(file))?;
                (verdict, None)
            }
            AttachmentContent::Part { message, part } => {
                let origin = (*message, Some(part.clone()));
                let bytes = store
                    .fetch_for_compose(*message, part.clone(), None)
                    .await
                    .map_err(|_| unread(file))?;
                if called_off.get() {
                    return Ok(Outgoing::Stopped);
                }
                let (verdict, bytes) = inspect(file, bytes, inspectors).await;
                (verdict, Some((bytes, Some(origin))))
            }
            AttachmentContent::Message(id) => {
                let origin = (*id, None);
                let result = store.query_raw(Query::ForwardedMessage { id: *id }).await;
                let Ok(Response::ForwardedMessage(message)) = result else {
                    return Err(unread(file));
                };
                if called_off.get() {
                    return Ok(Outgoing::Stopped);
                }
                let (verdict, bytes) = inspect(file, message.0, inspectors).await;
                (verdict, Some((bytes, Some(origin))))
            }
        };
        // Stop releases the editor while the inspector may still be running.
        if called_off.get() {
            return Ok(Outgoing::Stopped);
        }
        match verdict.decision {
            PolicyDecision::Deny => return Err(Issue::AttachmentBlocked),
            PolicyDecision::Warn | PolicyDecision::Confirm
                if verdict.suspect || !verdict.uninspected =>
            {
                risky.push(file.name.clone());
            }
            _ => {}
        }
        if verdict.uninspected {
            uninspected.push(file.name.clone());
        }
        if let Some((bytes, origin)) = snapshot {
            // A forward's source can change during inspection or confirmation.
            // Replace the reference only in the submission, never the editor.
            let lease = store.stage_attachment(bytes, None).await.map_err(|_| {
                Issue::Files(vec![FileProblem::StageFailed(file.name.clone().into())])
            })?;
            file.content = lease.content_from(origin);
            leases.push(lease);
        }
    }
    let risky = (!risky.is_empty()).then(|| risky.join("\n"));
    Ok(if !uninspected.is_empty() {
        Outgoing::Uninspected {
            names: uninspected.join("\n").into(),
            risky,
        }
    } else {
        risky.map_or(Outgoing::Clear, Outgoing::Risky)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarding_excludes_the_same_catalog_part_but_not_a_same_named_sibling() {
        let message = MessageId::new(31);
        let part = PartId("2".to_owned());
        let forwarded = NewAttachment {
            name: "invoice.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            content_id: None,
            content: AttachmentContent::Part {
                message,
                part: part.clone(),
            },
        };
        let catalog = NewAttachment {
            content: AttachmentContent::Staged {
                token: "copy".to_owned(),
                size: 7,
                source: Some(AttachmentRef {
                    message,
                    generation: 42,
                    part,
                }),
                expected_sender: None,
                copied_from: None,
            },
            ..forwarded.clone()
        };
        let sibling = NewAttachment {
            content: AttachmentContent::Part {
                message,
                part: PartId("3".to_owned()),
            },
            ..forwarded.clone()
        };
        let existing = [existing_part(&forwarded).unwrap()];
        assert!(existing.contains(&existing_part(&catalog).unwrap()));
        assert!(!existing.contains(&existing_part(&sibling).unwrap()));
    }

    #[test]
    fn local_read_rejects_shrink_growth_and_unrepresentable_lengths() {
        let data = b"regular file".as_slice();
        let len = u64::try_from(data.len()).unwrap();
        assert_eq!(read_snapshot(data, len).unwrap(), data);
        assert_eq!(
            read_snapshot(data, len + 1).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            read_snapshot(data, len - 1).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(read_snapshot(data, u64::MAX).is_err());
        assert_eq!(
            read_snapshot(io::empty(), 1 << 40).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(read_snapshot(io::repeat(1), 0).is_err());
        assert!(read_snapshot(io::empty(), 0).unwrap().is_empty());
    }

    #[test]
    fn streaming_uses_one_bounded_chunk_and_rejects_late_length_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample");
        let size = u64::try_from(ATTACHMENT_CHUNK_BYTES * 2 + 1).unwrap();
        let writer = File::create(&path).unwrap();
        for delta in [-1, 0, 1] {
            writer.set_len(size).unwrap();
            let input = read_local(&path, true).unwrap();
            assert!(matches!(input, LocalRead::Stream(..)));
            if let LocalRead::Stream(file, expected) = input {
                let (file, first) = read_chunk(file, expected, expected).unwrap();
                assert_eq!(first.len(), ATTACHMENT_CHUNK_BYTES);
                let remaining = expected - u64::try_from(first.len()).unwrap();
                let (file, second) = read_chunk(file, remaining, expected).unwrap();
                assert_eq!(second.len(), ATTACHMENT_CHUNK_BYTES);
                writer
                    .set_len(size.checked_add_signed(delta).unwrap())
                    .unwrap();
                let last = read_chunk(file, 1, expected);
                match delta {
                    -1 => assert_eq!(last.unwrap_err().kind(), io::ErrorKind::UnexpectedEof),
                    0 => assert_eq!(last.unwrap().1, [0]),
                    _ => assert_eq!(last.unwrap_err().kind(), io::ErrorKind::InvalidData),
                }
            }
        }
    }

    #[component]
    fn StoppedInspection() -> impl IntoElement {
        use crate::extensions::{AttachmentSecurityInspectorRegistration, ExtensionId};

        let store = Store::start(crate::backend::open_ephemeral);
        let extensions = Extensions::new();
        let finished = signal(false);
        spawn(async move {
            let mut draft = super::super::new_draft(
                fluxmail_proto::ComposeId(1),
                fluxmail_proto::AccountId::new(1),
            );
            draft.attachments = vec![
                NewAttachment {
                    name: "note.txt".to_owned(),
                    mime_type: "text/plain".to_owned(),
                    content_id: None,
                    content: AttachmentContent::Bytes(Bytes(b"note".to_vec())),
                };
                2
            ];
            for strip_recommended in [false, true] {
                let called_off = Rc::new(Cell::new(false));
                let stop = Rc::clone(&called_off);
                let token = extensions.register_security_inspector(
                    AttachmentSecurityInspectorRegistration::new(
                        ExtensionId::new("test.stop"),
                        "Policy",
                        move |_| {
                            assert!(!stop.replace(true), "inspected the next file after Stop");
                            async move {
                                Ok(fluxmail_proto::AttachmentSecurityReport {
                                    strip_recommended,
                                    ..Default::default()
                                })
                            }
                        },
                    ),
                );
                let mut leases = Vec::new();
                assert_eq!(
                    check_outgoing(
                        &mut draft.attachments,
                        store,
                        Some(extensions),
                        &mut leases,
                        &called_off,
                    )
                    .await,
                    Ok(Outgoing::Stopped)
                );
                assert!(called_off.get());
                token.unregister();
            }
            finished.set(true);
        });
        when(finished, || text("Inspection stopped"))
    }

    #[test]
    fn stop_during_inspection_skips_risk_confirmation_and_remaining_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut config =
            nsh_engine::EngineConfig::new(crate::configure_root(nsh_core::element::Root::of::<
                StoppedInspection,
            >()));
        config.data_dir = Some(dir.path().to_owned());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.wait_for("Inspection stopped").unwrap();
    }

    fn large_payload() -> Vec<u8> {
        let mut payload = vec![b'x'; 2 * ATTACHMENT_CHUNK_BYTES];
        payload.extend_from_slice(b"private");
        payload
    }

    #[component]
    fn LargeImport() -> impl IntoElement {
        use crate::extensions::{AttachmentSecurityInspectorRegistration, ExtensionId};

        let store = Store::start(crate::backend::open_ephemeral);
        let extensions = Extensions::new();
        let finished = signal(false);
        effect(move || {
            if store.load() != crate::store::Load::Ready {
                return;
            }
            let path = data_dir().unwrap().join("large.txt");
            spawn(async move {
                let (mut file, lease) = read_import(PickedFile::new(path.clone()), store)
                    .await
                    .unwrap();
                let mut leases = vec![lease.unwrap()];
                let expected = large_payload();
                let probe = leases.first().unwrap().probe().unwrap();
                assert_eq!(
                    probe.sha256,
                    crate::attachment_security::sha256_hex(&expected)
                );
                assert_eq!(probe.prefix.0, expected.split_at(512).0);
                let mut draft = super::super::new_draft(
                    fluxmail_proto::ComposeId(1),
                    fluxmail_proto::AccountId::new(1),
                );
                draft.attachments.push(file.clone());
                let files = &mut draft.attachments;
                let called_off = Cell::new(false);
                assert_eq!(
                    check_outgoing(files, store, Some(extensions), &mut leases, &called_off).await,
                    Ok(Outgoing::Clear)
                );
                if let AttachmentContent::Staged { size, .. } = &mut file.content {
                    *size += 1;
                }
                assert_eq!(
                    inspect_staged(&file, store, Some(extensions), &leases).await,
                    None
                );

                let token = extensions.register_security_inspector(
                    AttachmentSecurityInspectorRegistration::new(
                        ExtensionId::new("test.sealed"),
                        "Policy",
                        move |input| {
                            let matches = !input.is_partial && &*input.bytes == expected.as_slice();
                            async move {
                                Ok(fluxmail_proto::AttachmentSecurityReport {
                                    block_forward: matches,
                                    ..Default::default()
                                })
                            }
                        },
                    ),
                );
                assert_eq!(
                    check_outgoing(files, store, Some(extensions), &mut leases, &called_off).await,
                    Err(Issue::AttachmentBlocked)
                );
                token.unregister();
                finished.set(true);
            });
        });
        when(finished, || text("Large import checked"))
    }

    #[test]
    fn large_local_import_and_resend_give_current_inspectors_the_exact_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("large.txt"), large_payload()).unwrap();
        let mut config =
            nsh_engine::EngineConfig::new(crate::configure_root(nsh_core::element::Root::of::<
                LargeImport,
            >()));
        config.data_dir = Some(dir.path().to_owned());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.wait_for("Large import checked").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn local_read_refuses_devices_even_when_they_report_zero_length() {
        assert_eq!(
            read_local(Path::new("/dev/null"), true).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
