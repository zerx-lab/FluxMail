//! Present only this list's retention task and apply confirmed changes.
use fluxmail_proto::{Attachment, MessageId};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{
        Store,
        attachment_retention::{Phase, Problem, RetentionTask},
    },
    ui,
};

#[derive(Clone, Copy)]
pub(super) struct Retention(RetentionTask);

impl Retention {
    pub fn new(store: Store, display: Signal<super::Display>) -> Self {
        let task = store.retention_task();
        effect(move || {
            if let Some((source, keep)) = task.next_commit() {
                display.update(|d| {
                    d.set_retained(&source, keep);
                    while let Some((source, keep)) = task.next_commit() {
                        d.set_retained(&source, keep);
                    }
                });
            }
        });
        Self(task)
    }

    pub fn completion(self) -> Option<String> {
        (self.0.phase() == Phase::Finished).then(|| {
            let (done, total) = self.0.progress();
            nsh_core::t!("attachments.offline.count", done = done, total = total)
        })
    }

    pub fn start(self, files: Vec<(MessageId, u64, Attachment)>, keep: bool) {
        self.0.start(files, keep);
    }

    pub fn dismiss(self) {
        self.0.dismiss();
    }

    pub fn busy(self) -> bool {
        self.0.busy()
    }

    pub fn modal(self) -> impl IntoElement {
        let task = self.0;
        when(
            move || self.busy(),
            move || {
                let close = move || task.stop();
                let title = move || {
                    if task.keeping() {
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
                                    let (done, total) = task.progress();
                                    nsh_core::t!(
                                        "attachments.offline.count",
                                        done = done,
                                        total = total
                                    )
                                }))
                                .child(ui::caption(move || task.name()).truncate())
                                .child(dynamic(move || match task.phase() {
                                    Phase::Error(problem) => ui::caption(tr(match problem {
                                        Problem::Full => "attachments.offline.full",
                                        Problem::Stale => "attachments.offline.stale",
                                        Problem::Failed => "attachments.offline.failed",
                                    }))
                                    .into_element(),
                                    phase => ui::loading_banner(if phase == Phase::Stopping {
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
                                    .disabled(move || task.phase() == Phase::Stopping)
                                    .on_press(close),
                            )
                            .child(when(
                                move || matches!(task.phase(), Phase::Error(_)),
                                move || {
                                    ui::button(ui::Variant::Primary, tr("common.retry"))
                                        .test_id("attachment-retention-retry")
                                        .on_press(move || task.retry())
                                },
                            )),
                        ),
                )
            },
        )
    }
}
