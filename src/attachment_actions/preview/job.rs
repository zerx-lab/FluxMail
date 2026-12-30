//! Preview loading, inspection and rendering, guarded by the active request.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use fluxmail_proto::{
    Attachment, AttachmentAction, AttachmentLocation, AttachmentRef, AttachmentSecurityReport,
    MessageId, PartId,
};
use nsh_core::cache_dir;
use nsh_core::element::blocking;
use nsh_core::prelude::{IntoElement, SharedString, spawn, view};

use super::super::{AttachmentActions, AttachmentData, record_use};
use super::{AttachmentPreviewState, PreviewRequest};
use crate::attachment_preview::{
    FetchStrategy, ParsedPreview, PreviewLabels, archive_kind, extract_archive_entry,
    parse_attachment_preview, parse_zip_central_directory_from_tail, plan_fetch_strategy,
    shows_from_prefix,
};
use crate::attachment_security::{
    PolicyDecision, evaluate_action, finding_text, inspect_attachment_metadata,
};
use crate::extensions::AttachmentViewerContext;
use crate::mail_security::sanitize_filename;
use crate::store::Message;
use crate::ui::reader::PreviewStage;

// A stage of an earlier request may still act as the next one opens. It must
// never supply the active bytes.
fn next_preview_request() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn open_preview(
    actions: AttachmentActions,
    message: MessageId,
    attachments: Rc<[Attachment]>,
    index: usize,
    request: PreviewRequest,
) {
    let Some(attachment) = attachments.get(index).cloned() else {
        return;
    };
    actions.cancel_preview_task();
    let seq = next_preview_request();
    // A draft's files are here already, and only come whole.
    let whole = request == PreviewRequest::Full || actions.draft.is_some();
    let strategy = plan_fetch_strategy(&attachment, whole);
    let metadata_only =
        strategy == FetchStrategy::MetadataOnly && !matches!(request, PreviewRequest::Entry(_));
    let stage = if metadata_only {
        PreviewStage::Parsed(Box::new(
            crate::attachment_preview::ParsedPreview::Unsupported {
                mime: attachment.mime_type.clone(),
            },
        ))
    } else {
        PreviewStage::Loading
    };
    // Never pair the old document with the new message's title or actions.
    actions.preview.set(Some(AttachmentPreviewState {
        message,
        generation: actions.generation,
        attachments,
        index,
        request: request.clone(),
        extracted: None,
        can_load_full: false,
        security: inspect_attachment_metadata(&attachment),
        stage: Rc::new(stage),
        request_seq: seq,
    }));
    if metadata_only {
        return;
    }
    let job = PreviewJob {
        actions,
        message,
        seq,
    };
    let task = actions.owner.run(|| {
        spawn(async move {
            if let Err(error) = job.load(attachment, strategy, request).await
                && job.current()
            {
                actions.store.report("notifications.attachment", error);
                job.update(|state| state.stage = Rc::new(PreviewStage::Failed));
            }
        })
    });
    actions.preview_task.replace(Some(task));
}

#[derive(Clone, Copy)]
struct PreviewJob {
    actions: AttachmentActions,
    message: MessageId,
    seq: u64,
}

impl PreviewJob {
    fn current(self) -> bool {
        self.actions.owner.is_live()
            && self.actions.preview.with_untracked(|current| {
                current
                    .as_ref()
                    .is_some_and(|state| state.request_seq == self.seq)
            })
    }

    fn update(self, f: impl FnOnce(&mut AttachmentPreviewState)) {
        if self.current() {
            self.actions.preview.update(|current| {
                if let Some(state) = current {
                    f(state);
                }
            });
        }
    }

    async fn load(
        self,
        mut attachment: Attachment,
        strategy: FetchStrategy,
        request: PreviewRequest,
    ) -> Result<(), Message> {
        let message = self.message;
        let actions = self.actions.bind(message).await?;
        if !self.current() {
            return Ok(());
        }
        let store = actions.store;
        self.update(|state| state.generation = actions.generation);
        let protected = attachment.part.0.starts_with("secure:");
        let mut partial = false;
        let mut tail = false;
        let cached = actions.cached_part(message, &attachment.part);
        let from_cache = cached.is_some();
        let bytes = match (cached, strategy) {
            (Some(bytes), _) => bytes,
            (_, FetchStrategy::PrefixRange(limit))
                if !matches!(request, PreviewRequest::Entry(_)) =>
            {
                let bytes = store
                    .attachment(
                        message,
                        attachment.part.clone(),
                        actions.generation,
                        Some((0, limit)),
                    )
                    .await?;
                partial = u64::try_from(bytes.len()).unwrap_or(0) < attachment.size;
                if partial && !shows_from_prefix(&attachment, &bytes) {
                    partial = false;
                    actions.full(message, attachment.part.clone()).await?
                } else {
                    Arc::new(bytes)
                }
            }
            (_, FetchStrategy::ZipTailRange(window))
                if !matches!(request, PreviewRequest::Entry(_)) =>
            {
                let offset = attachment.size.saturating_sub(window);
                match store
                    .attachment(
                        message,
                        attachment.part.clone(),
                        actions.generation,
                        Some((offset, window)),
                    )
                    .await
                {
                    Ok(bytes) => {
                        tail = true;
                        partial = true;
                        Arc::new(bytes)
                    }
                    Err(_) => actions.full(message, attachment.part.clone()).await?,
                }
            }
            _ => actions.full(message, attachment.part.clone()).await?,
        };
        if actions.draft.is_some() {
            // A quoted file has no known size until it is read.
            attachment.size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            self.update(|state| {
                let mut files = state.attachments.to_vec();
                if let Some(file) = files.get_mut(state.index) {
                    file.size = attachment.size;
                }
                state.attachments = files.into();
            });
        }
        let mut data = AttachmentData::from_part(
            message,
            actions.generation,
            attachment,
            bytes,
            actions.original.is_some(),
        );
        if from_cache {
            data.validate(store).await?;
        }
        // Tail metadata, full archives and extracted entries all pass through
        // the same policy, including extension security inspectors.
        let Some(mut report) = self.inspect(&data, partial).await? else {
            return Ok(());
        };
        if tail {
            if let Some(parsed) =
                parse_zip_central_directory_from_tail(&data.bytes, data.attachment.size)
            {
                self.parsed(parsed, report, true, data.source);
                return Ok(());
            }
            data.bytes = actions.full(message, data.attachment.part.clone()).await?;
            partial = false;
            let Some(full) = self.inspect(&data, false).await? else {
                return Ok(());
            };
            report = full;
        }
        if let PreviewRequest::Entry(path) = request {
            data = extract_entry(data, path).await?;
            self.update(|state| state.extracted = Some(data.clone()));
            let Some(entry) = self.inspect(&data, false).await? else {
                return Ok(());
            };
            report = entry;
        }
        self.render(
            data,
            report,
            partial,
            (!protected).then(cache_dir).flatten(),
        )
        .await;
        Ok(())
    }

    async fn inspect(
        self,
        data: &AttachmentData,
        partial: bool,
    ) -> Result<Option<AttachmentSecurityReport>, Message> {
        if !self.current() {
            return Ok(None);
        }
        let report = data
            .inspect(
                self.actions.extensions,
                self.message,
                AttachmentAction::Preview,
                partial,
            )
            .await?;
        if !self.current() {
            return Ok(None);
        }
        if evaluate_action(&report, AttachmentAction::Preview) != PolicyDecision::Deny {
            return Ok(Some(report));
        }
        let reason = report
            .findings
            .first()
            .map(|finding| SharedString::from(finding_text(finding)))
            .unwrap_or_else(|| {
                SharedString::from(nsh_core::t!(
                    "mail.reader.attachment_security_blocked_preview"
                ))
            });
        self.update(|state| {
            state.security = report;
            state.stage = Rc::new(PreviewStage::Blocked { reason });
        });
        Ok(None)
    }

    fn parsed(
        self,
        parsed: ParsedPreview,
        report: AttachmentSecurityReport,
        is_partial: bool,
        source: Option<AttachmentRef>,
    ) {
        self.update(|state| {
            if !matches!(parsed, ParsedPreview::Unsupported { .. }) {
                record_use(self.actions.store, source);
            }
            state.security = report;
            // More of a file that shows nothing would not show either.
            state.can_load_full =
                is_partial && !matches!(parsed, ParsedPreview::Unsupported { .. });
            state.stage = Rc::new(PreviewStage::Parsed(Box::new(parsed)));
        });
    }

    async fn render(
        self,
        data: AttachmentData,
        report: AttachmentSecurityReport,
        is_partial: bool,
        cache_root: Option<PathBuf>,
    ) {
        let extensions = self.actions.extensions;
        let message = self.message;
        let attachment = &data.attachment;
        let viewers = extensions.attachment_viewers();
        if !viewers.is_empty() {
            let safe_name = sanitize_filename(
                attachment.name.as_deref(),
                &nsh_core::t!("mail.reader.attachment_unnamed"),
            );
            let ctx_for_render = AttachmentViewerContext {
                message_id: message.get(),
                part: SharedString::from(attachment.part.0.clone()),
                name: SharedString::from(safe_name.name),
                mime_type: SharedString::from(attachment.mime_type.clone()),
                detected_mime: report.detected_mime.clone().map(SharedString::from),
                size: attachment.size,
                bytes: Rc::from(data.bytes.as_slice()),
            };
            if viewers.iter().any(|v| (v.matcher)(&ctx_for_render)) {
                self.update(|state| {
                    state.security = report;
                    state.can_load_full = is_partial;
                    let source = std::cell::Cell::new(data.source);
                    state.stage = Rc::new(PreviewStage::Custom(Rc::new(move || {
                        let Some(viewer) = extensions.render_attachment_viewer(&ctx_for_render)
                        else {
                            return view().into_element();
                        };
                        if self.current() {
                            record_use(self.actions.store, source.take());
                        }
                        viewer
                    })));
                });
                return;
            }
        }

        let att_for_parse = attachment.clone();
        let bytes = data.bytes;
        let labels = PreviewLabels::current();
        let parsed = blocking(move || {
            parse_attachment_preview(
                &att_for_parse,
                &bytes,
                is_partial,
                cache_root.as_deref(),
                &labels,
            )
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);

        if !self.current() {
            return;
        }

        match parsed {
            Ok(parsed) => self.parsed(parsed, report, is_partial, data.source),
            Err(err) => {
                log::warn!("attachment preview parse failed: {err}");
                self.update(|state| {
                    state.security = report;
                    state.can_load_full = is_partial;
                    state.stage = Rc::new(PreviewStage::Parsed(Box::new(
                        crate::attachment_preview::ParsedPreview::Unsupported {
                            mime: attachment.mime_type.clone(),
                        },
                    )));
                });
            }
        }
    }
}

async fn extract_entry(
    data: AttachmentData,
    entry_path: String,
) -> Result<AttachmentData, Message> {
    let parent = data.attachment;
    let kind = archive_kind(&parent, &data.bytes);
    let entry_name = entry_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_owned();
    let part = PartId(format!("{}!{entry_path}", parent.part.0));
    let entry_bytes = blocking(move || extract_archive_entry(&data.bytes, kind, &entry_path))
        .await
        .map_err(|e| Message::Internal(e.to_string()))?
        .map_err(Message::Unavailable)?;
    Ok(AttachmentData {
        source: None,
        catalog: data.catalog,
        attachment: Attachment {
            part,
            name: Some(entry_name),
            mime_type: "application/octet-stream".to_owned(),
            size: u64::try_from(entry_bytes.len()).unwrap_or(u64::MAX),
            content_id: None,
            inline: false,
            location: AttachmentLocation::Cached,
        },
        bytes: Arc::new(entry_bytes),
    })
}
