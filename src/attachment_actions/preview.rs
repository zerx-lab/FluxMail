//! Page-owned preview navigation and modal actions.

mod job;

use std::rc::Rc;

use fluxmail_proto::{Attachment, AttachmentLocation, AttachmentSecurityReport, MessageId};
use nsh_core::prelude::{IntoElement, SharedString, when};

use super::export::attachment_filename;
use super::{AttachmentActions, AttachmentData, AttachmentSource};
use crate::mail_security::{format_file_size, sanitize_filename};
use crate::ui::reader as styled;
use crate::ui::reader::{PreviewSnapshot, PreviewStage};
use job::open_preview;

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreviewRequest {
    Automatic,
    Full,
    Entry(String),
}

enum PreviewCommand {
    Select(usize),
    Previous,
    Next,
    Full,
    Entry(String),
    BackToArchive,
    Retry,
}

#[derive(Clone, PartialEq)]
pub(super) struct AttachmentPreviewState {
    message: MessageId,
    generation: Option<u64>,
    attachments: Rc<[Attachment]>,
    index: usize,
    request: PreviewRequest,
    extracted: Option<AttachmentData>,
    can_load_full: bool,
    security: AttachmentSecurityReport,
    stage: Rc<PreviewStage>,
    request_seq: u64,
}

impl AttachmentPreviewState {
    fn active_attachment(&self) -> Option<&Attachment> {
        self.attachments.get(self.index)
    }

    fn active_file(&self) -> Option<AttachmentSource> {
        match self.request {
            PreviewRequest::Entry(_) => self.extracted.clone().map(AttachmentSource::Entry),
            _ => Some(AttachmentSource::Part(self.active_attachment()?.clone())),
        }
    }

    fn navigate(&self, command: PreviewCommand) -> Option<(usize, PreviewRequest)> {
        let next = match command {
            PreviewCommand::Select(index) => (index, PreviewRequest::Automatic),
            PreviewCommand::Previous => (self.index.checked_sub(1)?, PreviewRequest::Automatic),
            PreviewCommand::Next => (self.index + 1, PreviewRequest::Automatic),
            PreviewCommand::Full => (self.index, PreviewRequest::Full),
            PreviewCommand::Entry(path) => (self.index, PreviewRequest::Entry(path)),
            PreviewCommand::BackToArchive => (self.index, PreviewRequest::Automatic),
            PreviewCommand::Retry => (self.index, self.request.clone()),
        };
        (next.0 < self.attachments.len()).then_some(next)
    }
}

impl AttachmentActions {
    fn for_preview(self) -> Self {
        let generation = self
            .preview
            .with_untracked(|p| p.as_ref().and_then(|p| p.generation));
        Self { generation, ..self }
    }

    /// Whether the preview is open (tracked).
    pub(crate) fn previewing(self) -> bool {
        self.preview.with(Option::is_some)
    }

    pub(crate) fn preview_message(self) -> Option<MessageId> {
        self.preview
            .with_untracked(|state| state.as_ref().map(|state| state.message))
    }

    fn preview_busy(self) -> bool {
        self.preview.with(|preview| {
            preview.as_ref().is_some_and(|state| {
                let part = match &state.extracted {
                    Some(entry) => Some(&entry.attachment.part),
                    None => state.active_attachment().map(|file| &file.part),
                };
                part.is_some_and(|part| self.busy(state.message, part))
            })
        })
    }

    pub(crate) fn preview(self, message: MessageId, files: Rc<[Attachment]>, index: usize) {
        self.cache.with(|cache| cache.select(Some(message)));
        open_preview(self, message, files, index, PreviewRequest::Automatic);
    }

    fn cancel_preview_task(self) {
        if let Some(task) = self.preview_task.replace(None) {
            task.cancel();
        }
    }

    pub(crate) fn close(self) {
        self.cancel_preview_task();
        self.preview.set(None);
        if self.original.is_some() {
            self.cache.with(|cache| cache.select(None));
        }
    }

    pub(crate) fn modal(
        self,
        can_save_group: impl Fn(MessageId, usize) -> bool + Copy + 'static,
    ) -> impl IntoElement {
        let preview = self.preview;
        when(
            move || preview.with(Option::is_some),
            move || {
                let navigate = move |command| {
                    let next = preview.with_untracked(|cur| {
                        let state = cur.as_ref()?;
                        let (index, request) = state.navigate(command)?;
                        Some((state.message, Rc::clone(&state.attachments), index, request))
                    });
                    if let Some((id, list, index, request)) = next {
                        open_preview(self.for_preview(), id, list, index, request);
                    }
                };
                let active_file = move || {
                    preview.with_untracked(|cur| {
                        let state = cur.as_ref()?;
                        Some((state.message, state.active_file()?))
                    })
                };
                let group = move || {
                    preview.with_untracked(|cur| {
                        let state = cur.as_ref()?;
                        Some((state.message, Rc::clone(&state.attachments)))
                    })
                };
                let names: Vec<SharedString> = group()
                    .and_then(|(_, files)| {
                        (files.len() > 1).then(|| {
                            files
                                .iter()
                                .map(attachment_filename)
                                .map(SharedString::from)
                                .collect()
                        })
                    })
                    .unwrap_or_default();
                styled::attachment_preview_modal(
                    move || {
                        preview
                            .with(|current| {
                                current.as_ref().and_then(|state| {
                                    let att = state.active_attachment()?;
                                    let safe = sanitize_filename(
                                        att.name.as_deref(),
                                        &nsh_core::t!("mail.reader.attachment_unnamed"),
                                    );
                                    let displayed = state
                                        .extracted
                                        .as_ref()
                                        .map_or(att, |file| &file.attachment);
                                    Some(PreviewSnapshot {
                                        name: SharedString::from(safe.name),
                                        size_text: if displayed.size == 0
                                            && matches!(*state.stage, PreviewStage::Loading)
                                        {
                                            SharedString::default()
                                        } else {
                                            format_file_size(displayed.size).into()
                                        },
                                        location: displayed.location,
                                        index: state.index,
                                        total: state.attachments.len(),
                                        archive_entry: match &state.request {
                                            PreviewRequest::Entry(path) => {
                                                Some(path.clone().into())
                                            }
                                            _ => None,
                                        },
                                        entry_ready: state.extracted.is_some(),
                                        can_load_full: state.can_load_full,
                                        security: state.security.clone(),
                                        stage: Rc::clone(&state.stage),
                                    })
                                })
                            })
                            .unwrap_or_else(|| PreviewSnapshot {
                                name: SharedString::default(),
                                size_text: SharedString::default(),
                                location: AttachmentLocation::Remote,
                                index: 0,
                                total: 1,
                                archive_entry: None,
                                entry_ready: false,
                                can_load_full: false,
                                security: AttachmentSecurityReport::default(),
                                stage: Rc::new(PreviewStage::Loading),
                            })
                    },
                    move || navigate(PreviewCommand::Previous),
                    move || navigate(PreviewCommand::Next),
                    move || navigate(PreviewCommand::Full),
                    move |path| navigate(PreviewCommand::Entry(path)),
                    move || navigate(PreviewCommand::BackToArchive),
                    move || navigate(PreviewCommand::Retry),
                    styled::can_open_files().then_some(move || {
                        if let Some((id, file)) = active_file() {
                            self.for_preview().open_external(id, file);
                        }
                    }),
                    styled::can_save_files().then_some(move || {
                        if let Some((id, file)) = active_file() {
                            self.for_preview().save_single(id, file);
                        }
                    }),
                    names,
                    move |index| navigate(PreviewCommand::Select(index)),
                    self.original.map(|nav| {
                        move || {
                            if let Some((id, _)) = group() {
                                self.close();
                                nav.open_attachment_message(id);
                            }
                        }
                    }),
                    (styled::can_save_files()
                        && group().is_some_and(|(id, files)| can_save_group(id, files.len())))
                    .then_some(move || {
                        if let Some((id, files)) = group() {
                            self.for_preview().save_group(id, &files);
                        }
                    }),
                    move || self.preview_busy(),
                    move || self.saving_batch(),
                    move || self.close(),
                )
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::PartId;

    use super::*;

    #[test]
    fn retry_repeats_full_download_or_entry_without_exposing_the_archive() {
        let mut state = AttachmentPreviewState {
            message: MessageId::new(1),
            generation: None,
            attachments: Rc::from([Attachment {
                part: PartId("2".into()),
                name: Some("bundle.zip".into()),
                mime_type: "application/zip".into(),
                size: 2_000_000,
                content_id: None,
                inline: false,
                location: AttachmentLocation::Remote,
            }]),
            index: 0,
            request: PreviewRequest::Full,
            extracted: None,
            can_load_full: false,
            security: AttachmentSecurityReport::default(),
            stage: Rc::new(PreviewStage::Failed),
            request_seq: 1,
        };
        assert_eq!(
            state.navigate(PreviewCommand::Retry),
            Some((0, PreviewRequest::Full))
        );
        assert_eq!(state.navigate(PreviewCommand::Previous), None);
        assert_eq!(state.navigate(PreviewCommand::Next), None);
        assert_eq!(state.navigate(PreviewCommand::Select(1)), None);
        state.request = PreviewRequest::Entry("reports/march.txt".into());
        assert_eq!(
            state.navigate(PreviewCommand::Retry),
            Some((0, PreviewRequest::Entry("reports/march.txt".into())))
        );
        assert!(state.active_file().is_none());
        assert_eq!(
            state.navigate(PreviewCommand::BackToArchive),
            Some((0, PreviewRequest::Automatic))
        );
    }
}
