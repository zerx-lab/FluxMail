//! Attachments belong to one editor session. A catalog transfer commits as
//! one edit; local file reads can finish while their desktop tab is hidden.
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    rc::Rc,
};

use fluxmail_proto::{
    AttachmentContent, AttachmentRef, Bytes, Draft, MessageId, NewAttachment, PartId, Query,
    Response,
};
use nsh_core::{element::blocking, prelude::*};

use super::{AttachedFile, AttachmentOrigin, ComposeFields, ComposeSession, Issue};
use crate::{
    attachment_security::PolicyDecision,
    attachment_transfer::{ImportTarget, Imported, inspect},
    extensions::Extensions,
    nav::{ComposeRequest, Tab},
    store::{ComposeSender, StagedFile, Store},
    ui,
};

/// An in-memory optimization for small local files, not a sending limit.
const INLINE_BYTES: usize = 256 * 1024;

pub(super) type ImportOutcome = Result<(NewAttachment, Option<StagedFile>), Issue>;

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
    let files = session.request.with(|request| {
        if let ComposeRequest::WithAttachments { files, .. } = request {
            let files = Rc::clone(files);
            *request = ComposeRequest::New;
            Some(files)
        } else {
            None
        }
    });
    if let Some(files) = files {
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

pub(super) fn picker(
    open: Signal<bool>,
    session: &ComposeSession,
    fields: &ComposeFields,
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
            if open.try_get() == Some(true) {
                importing.try_set(false);
            }
        });
    });
    when(open, move || {
        let expected = stored(sender.get_untracked());
        let existing = stored(attachments.with_untracked(|list| {
            list.iter()
                .filter_map(|f| existing_part(&f.attachment))
                .collect()
        }));
        let accepted = stored(false);
        let accept: Rc<dyn Fn(Vec<Imported>) -> bool> = Rc::new(move |files| {
            if files.is_empty()
                || open.try_get() != Some(true)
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
            });
            true
        });
        let close: Rc<dyn Fn()> = Rc::new(move || {
            // A late completion from a disposed picker cannot close a later
            // picker (or clear its import lock) in the same editor.
            if expected.try_with(|_| ()).is_some() {
                batch(|| {
                    open.try_set(false);
                    importing.try_set(false);
                });
            }
        });
        super::super::attachment_picker(ImportTarget {
            sender: expected,
            existing,
            accept: stored(accept),
            close: stored(close),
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
    // The complete snapshot is required by the outgoing security inspectors.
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

fn read_local(path: &Path) -> io::Result<Vec<u8>> {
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
    let bytes = read_snapshot(&file, metadata.len())?;
    if file.metadata()?.len() != metadata.len() {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok(bytes)
}

pub(super) async fn read_import(
    path: PathBuf,
    store: Store,
    extensions: Extensions,
) -> ImportOutcome {
    let name = path.file_name().and_then(|n| n.to_str()).map_or_else(
        || nsh_core::t!("mail.reader.attachment_unnamed"),
        str::to_owned,
    );
    let bytes = blocking(move || read_local(&path))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| Issue::AttachmentReadFailed(name.clone().into()))?;
    let mut file = NewAttachment {
        name,
        mime_type: String::new(),
        content_id: None,
        content: AttachmentContent::Bytes(Bytes(Vec::new())),
    };
    let (decision, bytes) = inspect(&file, bytes, extensions).await;
    match decision {
        PolicyDecision::Deny => return Err(Issue::AttachmentImportBlocked(file.name.into())),
        PolicyDecision::Confirm | PolicyDecision::Warn => {
            if !confirm_risk(&file.name).await {
                return Err(Issue::AttachmentImportBlocked(file.name.into()));
            }
        }
        PolicyDecision::Allow => {}
    }
    if bytes.len() <= INLINE_BYTES {
        file.content = AttachmentContent::Bytes(Bytes(bytes));
        return Ok((file, None));
    }
    let lease = store
        .stage_attachment(bytes, None)
        .await
        .map_err(|_| Issue::AttachmentStageFailed(file.name.clone().into()))?;
    file.content = lease.content();
    Ok((file, Some(lease)))
}

pub(super) fn apply_imports(
    outcomes: Vec<ImportOutcome>,
    attachments: Signal<Vec<AttachedFile>>,
    next: Stored<u64>,
    issue: Signal<Option<Issue>>,
    dirty: Signal<bool>,
    saved_notice: Signal<bool>,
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
                    dirty.try_set(true);
                    saved_notice.try_set(false);
                }
                Err(problem) => {
                    issue.try_set(Some(problem));
                }
            }
        }
    });
}

async fn confirm_risk(name: &str) -> bool {
    ui::confirm_text(
        nsh_core::t!("compose.files.risk_title"),
        nsh_core::t!("compose.files.risk_detail", name = name),
        "compose.files.continue",
    )
    .await
    .unwrap_or(false)
}

/// Re-read immutable staged copies sequentially, never their original messages.
/// Both ordinary and scheduled sends must run the current security policy.
pub(super) async fn check_outgoing(
    draft: &mut Draft,
    store: Store,
    extensions: Extensions,
    leases: &mut Vec<StagedFile>,
) -> Result<bool, Issue> {
    for file in &mut draft.attachments {
        let (decision, snapshot) = match &mut file.content {
            AttachmentContent::Bytes(bytes) => {
                // The worker borrows no editor state. Move the submission's
                // buffer out and back instead of cloning a template payload.
                let payload = std::mem::take(&mut bytes.0);
                let (decision, payload) = inspect(file, payload, extensions).await;
                file.content = AttachmentContent::Bytes(Bytes(payload));
                (decision, None)
            }
            AttachmentContent::Staged { token, size, .. } => {
                let result = store
                    .query_raw(Query::StagedAttachment {
                        token: token.clone(),
                    })
                    .await;
                let Ok(Response::StagedAttachment(bytes)) = result else {
                    return Err(Issue::AttachmentReadFailed(file.name.clone().into()));
                };
                if u64::try_from(bytes.0.len()) != Ok(*size) {
                    return Err(Issue::AttachmentReadFailed(file.name.clone().into()));
                }
                (inspect(file, bytes.0, extensions).await.0, None)
            }
            AttachmentContent::Part { message, part } => {
                let bytes = store
                    .fetch_for_compose(*message, part.clone(), None)
                    .await
                    .map_err(|_| Issue::AttachmentReadFailed(file.name.clone().into()))?;
                let (decision, bytes) = inspect(file, bytes, extensions).await;
                (decision, Some(bytes))
            }
            AttachmentContent::Message(id) => {
                let result = store.query_raw(Query::MessageSource { id: *id }).await;
                let Ok(Response::MessageSource(message)) = result else {
                    return Err(Issue::AttachmentReadFailed(file.name.clone().into()));
                };
                let (decision, bytes) = inspect(file, message.raw.0, extensions).await;
                (decision, Some(bytes))
            }
        };
        match decision {
            PolicyDecision::Deny => return Err(Issue::AttachmentBlocked),
            PolicyDecision::Warn | PolicyDecision::Confirm => {
                if !confirm_risk(&file.name).await {
                    return Ok(false);
                }
            }
            PolicyDecision::Allow => {}
        }
        if let Some(bytes) = snapshot {
            // A forward's source can change during inspection or confirmation.
            // Replace the reference only in the submission, never the editor.
            let lease = store
                .stage_attachment(bytes, None)
                .await
                .map_err(|_| Issue::AttachmentStageFailed(file.name.clone().into()))?;
            file.content = lease.content();
            leases.push(lease);
        }
    }
    Ok(true)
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

    #[cfg(unix)]
    #[test]
    fn local_read_refuses_devices_even_when_they_report_zero_length() {
        assert_eq!(
            read_local(Path::new("/dev/null")).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
