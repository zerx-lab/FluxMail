//! Present only this list's retention task and apply confirmed changes.
//! Desktop shows it as a line under the list, which stays usable; touch holds
//! the screen with a dialog, and closing it stops the work.
use fluxmail_proto::{Attachment, MessageId};
use nsh_base::theme;
use nsh_core::{LiveRegion, element::after_answer, prelude::*};

use crate::{
    i18n::tr,
    store::{
        Store,
        attachment_retention::{Phase, Problem, RetentionTask},
    },
    ui::{
        self,
        attachments::{Cursor, Rows},
    },
};

/// A button of the line, and whether it has the focus. Nobody hears the focus
/// leave one that goes away with it, so it still says so then.
#[derive(Clone, Copy)]
struct Control {
    element: ElementRef,
    held: Stored<bool>,
}

impl Control {
    fn new() -> Self {
        let control = Self {
            element: element_ref(),
            held: stored(false),
        };
        control.element.on_focus_in(move || {
            control.held.replace(true);
        });
        control.element.on_focus_out(move || {
            control.held.replace(false);
        });
        control
    }
}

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

    fn completion(self) -> Option<String> {
        match self.0.phase() {
            Phase::Stopping => Some(nsh_core::t!("attachments.offline.stopping")),
            Phase::Finished => {
                let (done, total) = self.0.progress();
                Some(nsh_core::t!(
                    "attachments.offline.count",
                    done = done,
                    total = total
                ))
            }
            _ => None,
        }
    }

    pub fn start(self, files: Vec<(MessageId, u64, Attachment)>, keep: bool) {
        batch(|| {
            // A failed line gives way to the next task. A dialog is closed first.
            if is_desktop() && matches!(untracked(|| self.0.phase()), Phase::Error(_)) {
                self.0.stop();
            }
            self.0.start(files, keep);
        });
    }

    pub fn dismiss(self) {
        self.0.dismiss();
    }

    /// Whether the list's saves and retentions wait for this one. On desktop a
    /// failed task holds nothing back.
    pub fn busy(self) -> bool {
        if is_desktop() {
            self.0.phase() == Phase::Running
        } else {
            self.0.busy()
        }
    }

    /// Whether the task's dialog has the screen.
    pub fn blocks(self) -> bool {
        !is_desktop() && self.busy()
    }

    /// What stands over the list's footer: on desktop the whole task, on
    /// touch what is left to say once the dialog has gone. A button that goes
    /// away with the focus hands it on, to the line or to `cursor`'s row.
    pub fn line(self, cursor: Cursor, display: Signal<super::Display>) -> AnyElement {
        if !is_desktop() {
            return dynamic(move || self.completion().map(|message| ui::caption(message).px_4()));
        }
        let task = self.0;
        let (retry, stop) = (Control::new(), Control::new());
        let back = move || {
            let place = display.with_untracked(|d| {
                cursor
                    .last()
                    .filter(|place| d.position(place).is_some())
                    .or_else(|| d.get(0).map(|row| row.place()))
            });
            if let Some(place) = place {
                cursor.focus(place);
            }
        };
        effect(move || {
            let phase = task.phase();
            let stays = !matches!(phase, Phase::Idle | Phase::Finished);
            let retried = !matches!(phase, Phase::Error(_)) && retry.held.replace(false);
            let stopped = !stays && stop.held.replace(false);
            if retried && stays {
                after_answer(move || stop.element.focus());
            } else if retried || stopped {
                back();
            }
        });
        let line = element_ref();
        line.on_focus_in(move || cursor.release(|_| false));
        when(
            move || task.phase() != Phase::Idle,
            move || ui::cross_fade(self.status_line(retry, stop).element_ref(&line)),
        )
        .into_element()
    }

    /// What the task is doing, how far it is, and how to end or resume it.
    fn status_line(self, retry: Control, stop: Control) -> View {
        let task = self.0;
        let status = move || {
            self.completion().unwrap_or_else(|| {
                let (done, total) = task.progress();
                if task.keeping() {
                    nsh_core::t!("attachments.offline.keeping", done = done, total = total)
                } else {
                    nsh_core::t!("attachments.offline.releasing", done = done, total = total)
                }
            })
        };
        let percent = move || {
            let (done, total) = task.progress();
            let percent = done.saturating_mul(100).checked_div(total);
            percent.map_or(0.0, |p| u8::try_from(p).map_or(100.0, f32::from))
        };
        let failed = move || matches!(task.phase(), Phase::Error(_));
        let name = move || {
            ui::caption(move || task.name())
                .truncate()
                .text_color(move || theme().muted_foreground)
        };
        view()
            .test_id("attachment-retention")
            .flex_row()
            .items_center()
            .gap_2()
            .px(ui::GUTTER)
            .py_1()
            .border_t(ui::HAIRLINE)
            .border_color(move || theme().border)
            .child(
                view().flex_1().min_w(px(0.0)).child(
                    when(failed, move || {
                        view()
                            .child(name())
                            .child(ui::inline_error(move || match task.phase() {
                                Phase::Error(problem) => tr(match problem {
                                    Problem::Full => "attachments.offline.full",
                                    Problem::Stale => "attachments.offline.stale_line",
                                    Problem::Failed => "attachments.offline.failed",
                                })(),
                                _ => String::new(),
                            }))
                    })
                    .otherwise(move || {
                        view()
                            .gap_1()
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        ui::caption(status)
                                            .tabular_nums()
                                            .role(AccessibilityRole::Status)
                                            .accessibility_live_region(|| LiveRegion::Polite),
                                    )
                                    .child(name().flex_1().min_w(px(0.0))),
                            )
                            .child(when(
                                move || matches!(task.phase(), Phase::Running | Phase::Stopping),
                                move || ui::progress_bar(status, percent),
                            ))
                    }),
                ),
            )
            .child(when(failed, move || {
                ui::sized_button(ui::Variant::Outline, ui::ButtonSize::Sm, tr("common.retry"))
                    .element_ref(&retry.element)
                    .test_id("attachment-retention-retry")
                    .on_press(move || task.retry())
            }))
            .child(when(
                move || task.phase() != Phase::Finished,
                move || {
                    // Stopping keeps the button, and so the focus, in place.
                    ui::sized_button(ui::Variant::Ghost, ui::ButtonSize::Sm, move || {
                        if failed() {
                            nsh_core::t!("data.dismiss")
                        } else {
                            nsh_core::t!("attachments.offline.stop")
                        }
                    })
                    .element_ref(&stop.element)
                    .test_id("attachment-retention-cancel")
                    .on_press(move || {
                        // A failed task leaves at once; the list glides into
                        // its room.
                        if failed() {
                            ui::unfold_rows();
                        }
                        task.stop();
                    })
                },
            ))
    }

    pub fn modal(self) -> impl IntoElement {
        let task = self.0;
        when(
            move || self.blocks(),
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
                                    _ => ui::loading_banner("attachments.offline.working")
                                        .into_element(),
                                })),
                        )
                        .child(
                            ui::dialog_footer(
                                ui::button(ui::Variant::Outline, tr("common.cancel"))
                                    .test_id("attachment-retention-cancel")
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
