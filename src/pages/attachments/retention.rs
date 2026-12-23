//! Keep one engine operation live at a time. Cancellation stops the queue and
//! releases the current lease, but a commit that won the race still counts.
use std::collections::VecDeque;

use fluxmail_proto::{Attachment, AttachmentRef, FailureKind, MessageId, Query, Response};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{RetentionLease, Store},
    ui,
};

type Files = VecDeque<(MessageId, u64, Attachment)>;

#[derive(Clone, Copy)]
pub(super) struct Retention {
    queue: Stored<Files>,
    lease: Stored<Option<RetentionLease>>,
    keep: Signal<bool>,
    progress: Signal<(usize, usize)>,
    finished: Signal<Option<(usize, usize)>>,
    error: Signal<Option<&'static str>>,
    cancel: Signal<bool>,
    running: Signal<bool>,
}

impl Retention {
    pub fn new(store: Store, display: Signal<super::Display>) -> Self {
        let task = Self {
            queue: stored(Files::new()),
            lease: stored(None),
            keep: signal(true),
            progress: signal((0, 0)),
            finished: signal(None),
            error: signal(None),
            cancel: signal(false),
            running: signal(false),
        };
        let _worker = resource(
            move || task.running.get().then_some(()),
            move |(), _| async move {
                task.process(store, display).await;
                task.running.set(false);
                Ok::<_, ()>(())
            },
        );
        // Keep completion local to this list. A global toast would follow
        // the user into the next dialog and cover its confirmation button.
        let _feedback = resource(
            move || task.finished.get(),
            move |_, _| async move {
                timer(std::time::Duration::from_secs(4)).await;
                task.finished.set(None);
                Ok::<_, ()>(())
            },
        );
        task
    }

    pub fn completion(self) -> Option<String> {
        self.finished.get().map(|(done, total)| {
            nsh_core::t!("attachments.offline.count", done = done, total = total)
        })
    }

    pub fn start(self, files: Vec<(MessageId, u64, Attachment)>, keep: bool) {
        if self.busy() || files.is_empty() {
            return;
        }
        self.finished.set(None);
        self.progress.set((0, files.len()));
        self.queue.replace(files.into());
        self.keep.set(keep);
        self.retry();
    }

    fn retry(self) {
        self.error.set(None);
        self.cancel.set(false);
        self.running.set(true);
    }

    fn stop(self) {
        self.cancel.set(true);
        self.lease.replace(None);
        if !self.running.get_untracked() {
            self.queue.with(Files::clear);
            self.error.set(None);
        }
    }

    pub fn busy(self) -> bool {
        self.running.get() || self.error.get().is_some()
    }

    async fn process(self, store: Store, display: Signal<super::Display>) {
        while !self.cancel.get_untracked() {
            let Some(source) = self.queue.with(|q| {
                q.front().map(|(message, generation, file)| AttachmentRef {
                    message: *message,
                    generation: *generation,
                    part: file.part.clone(),
                })
            }) else {
                break;
            };
            let Ok(lease) = store.begin_retention().await else {
                if self.cancel.get_untracked() {
                    break;
                }
                self.error.set(Some("attachments.offline.failed"));
                return;
            };
            if self.cancel.get_untracked() {
                break;
            }
            let operation = lease.operation();
            self.lease.replace(Some(lease));
            let retained = self.keep.get_untracked();
            let result = store
                .query_raw(Query::SetAttachmentRetained {
                    source: source.clone(),
                    retained,
                    operation,
                })
                .await;
            if let Some(lease) = self.lease.replace(None)
                && result.is_ok()
            {
                lease.finish();
            }
            let error = match result {
                Ok(Response::SetAttachmentRetained) => {
                    display.update(|d| d.set_retained(&source, retained));
                    self.queue.with(|q| {
                        q.pop_front();
                    });
                    self.progress.update(|p| p.0 += 1);
                    continue;
                }
                _ if self.cancel.get_untracked() => break,
                Ok(Response::AttachmentStorageFull) => "attachments.offline.full",
                Err(f) if matches!(f.kind, FailureKind::NotFound | FailureKind::Conflict) => {
                    "attachments.offline.stale"
                }
                _ => "attachments.offline.failed",
            };
            self.error.set(Some(error));
            return;
        }
        self.queue.with(Files::clear);
        self.finished.set(Some(self.progress.get_untracked()));
    }

    pub fn modal(self) -> impl IntoElement {
        when(
            move || self.busy(),
            move || {
                let close = move || self.stop();
                let title = move || {
                    if self.keep.get() {
                        nsh_core::t!("attachments.offline.keep")
                    } else {
                        nsh_core::t!("attachments.offline.release")
                    }
                };
                ui::modal(
                    title,
                    px(420.0),
                    ui::ModalPlacement::Center,
                    close,
                    view()
                        .test_id("attachment-retention")
                        .child(ui::dialog_header(title, close))
                        .child(
                            ui::dialog_body()
                                .gap_2()
                                .child(text(move || {
                                    let (done, total) = self.progress.get();
                                    nsh_core::t!(
                                        "attachments.offline.count",
                                        done = done,
                                        total = total
                                    )
                                }))
                                .child(
                                    ui::caption(move || {
                                        self.progress.with(|_| ());
                                        self.queue.with(|q| {
                                            q.front()
                                                .map(|(_, _, f)| {
                                                    f.name
                                                        .clone()
                                                        .unwrap_or_else(|| f.mime_type.clone())
                                                })
                                                .unwrap_or_default()
                                        })
                                    })
                                    .truncate(),
                                )
                                .child(dynamic(move || match self.error.get() {
                                    Some(key) => ui::caption(tr(key)).into_element(),
                                    None => ui::loading_banner(if self.cancel.get() {
                                        "attachments.offline.stopping"
                                    } else {
                                        "attachments.offline.working"
                                    })
                                    .into_element(),
                                })),
                        )
                        .child(
                            ui::dialog_footer(
                                ui::button(ui::Variant::Outline, tr("common.cancel"))
                                    .test_id("attachment-retention-cancel")
                                    .disabled(move || self.cancel.get())
                                    .on_press(close),
                            )
                            .child(when(
                                move || self.error.get().is_some(),
                                move || {
                                    ui::button(ui::Variant::Primary, tr("common.retry"))
                                        .test_id("attachment-retention-retry")
                                        .on_press(move || self.retry())
                                },
                            )),
                        ),
                )
            },
        )
    }
}
