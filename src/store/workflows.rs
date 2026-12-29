//! User-triggered local workflows. A failed message stops at the failed
//! step. Later messages still run and Undo covers only successful changes.

use fluxmail_proto::{FlagChange, MailboxId, MessageId, MessageSummary, TagId};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, rc::Rc};

use super::{
    Message, MoveKind, MoveReceipt, Moved, Preferences, Store,
    folders::{ArchiveTarget, archive_target},
};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum WorkflowEnd {
    #[default]
    Stay,
    Aside,
    Tomorrow,
    NextWeek,
    Archive,
}

#[derive(Clone, PartialEq, Eq, Default, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Workflow {
    pub(crate) name: String,
    pub(crate) read: bool,
    pub(crate) star: bool,
    pub(crate) pin: bool,
    pub(crate) tag: Option<TagId>,
    pub(crate) end: WorkflowEnd,
}

impl Workflow {
    pub(crate) fn has_steps(&self) -> bool {
        self.read || self.star || self.pin || self.tag.is_some() || self.end != WorkflowEnd::Stay
    }
}

#[derive(Clone, Debug)]
enum Step {
    Flags { read: bool, star: bool },
    Tag(TagId),
    Pin,
    Aside,
    Snooze { before: Option<i64>, until: i64 },
    Archive(MailboxId),
}

#[derive(Clone)]
struct Completed {
    id: MessageId,
    source: MailboxId,
    step: Step,
}

impl Store {
    pub(crate) fn workflow_busy(self) -> bool {
        self.workflow_busy.get()
    }

    /// Resolve folder permissions and the chosen account's own destination
    /// before doing any part of the workflow.
    fn steps(
        self,
        prefs: Preferences,
        flow: &Workflow,
        row: &MessageSummary,
        until: Option<i64>,
    ) -> Result<Vec<Step>, Message> {
        let folders = self.mailboxes();
        let source = folders
            .iter()
            .find(|f| f.id == row.mailbox && f.account == row.account && f.selectable)
            .ok_or(Message::NotFound)?;
        let read = flow.read && !row.flags.seen;
        let star = flow.star && !row.flags.flagged;
        let mut steps = Vec::new();
        if read || star {
            if source.rights.is_some_and(|rights| !rights.write) {
                return Err(Message::MailOperation);
            }
            steps.push(Step::Flags { read, star });
        }
        if let Some(tag) = flow.tag {
            if self.tag(tag).is_none() {
                return Err(Message::Label("workflow.missing_tag"));
            }
            if !self.message_tags(row).iter().any(|known| known.id == tag) {
                steps.push(Step::Tag(tag));
            }
        }
        if flow.pin && !row.pinned {
            steps.push(Step::Pin);
        }
        match flow.end {
            WorkflowEnd::Aside if !row.set_aside => steps.push(Step::Aside),
            WorkflowEnd::Tomorrow | WorkflowEnd::NextWeek => {
                let until = until.ok_or(Message::Label("workflow.no_time"))?;
                if row.snoozed_until != Some(until) {
                    steps.push(Step::Snooze {
                        before: row.snoozed_until,
                        until,
                    });
                }
            }
            WorkflowEnd::Archive => {
                if !self
                    .accounts()
                    .iter()
                    .any(|a| a.id == row.account && a.settings.is_some())
                {
                    return Err(Message::Label("workflow.no_archive"));
                }
                match archive_target(&folders, source, prefs.archive_folder(row.account)) {
                    ArchiveTarget::Move(to) => steps.push(Step::Archive(to)),
                    ArchiveTarget::Already => {}
                    ArchiveTarget::Choose(_) | ArchiveTarget::Unavailable => {
                        return Err(Message::Label("workflow.no_archive"));
                    }
                }
            }
            WorkflowEnd::Stay | WorkflowEnd::Aside => {}
        }
        Ok(steps)
    }

    async fn apply_step(self, id: MessageId, step: &Step) -> Result<(), Message> {
        match *step {
            Step::Flags { read, star } => {
                self.set_flags(
                    id,
                    FlagChange {
                        seen: read.then_some(true),
                        flagged: star.then_some(true),
                        ..FlagChange::default()
                    },
                )
                .await
            }
            Step::Tag(tag) => self.set_tags(vec![id], vec![tag], Vec::new()).await,
            Step::Pin => self.set_pinned(vec![id], true).await,
            Step::Aside => self.set_aside(vec![id], true).await,
            Step::Snooze { until, .. } => self.snooze(vec![id], Some(until)).await,
            Step::Archive(to) => self.move_message(id, to).await,
        }
    }

    async fn apply_workflow(
        self,
        prefs: Preferences,
        id: MessageId,
        flow: &Workflow,
        until: Option<i64>,
        changes: &mut Vec<Completed>,
    ) -> Result<(), Message> {
        // The menu may have been open through a sync or automatic read mark.
        let row = self.message_summary(id).await?;
        for step in self.steps(prefs, flow, &row, until)? {
            self.apply_step(id, &step).await?;
            changes.push(Completed {
                id,
                source: row.mailbox,
                step,
            });
        }
        Ok(())
    }

    pub(crate) fn run_workflow(
        self,
        prefs: Preferences,
        flow: Workflow,
        targets: Vec<MessageSummary>,
    ) {
        if self.workflow_busy.get_untracked() || !flow.has_steps() {
            return;
        }
        let mut seen = HashSet::new();
        let ids = targets
            .into_iter()
            .filter_map(|row| seen.insert(row.id).then_some(row.id))
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return;
        }
        let until = match flow.end {
            WorkflowEnd::Tomorrow => crate::ui::snooze_tomorrow_morning(),
            WorkflowEnd::NextWeek => crate::ui::snooze_next_week(),
            _ => None,
        };
        self.workflow_busy.set(true);
        self.run_operation(async move {
            let mut changes = Vec::new();
            let mut failed = 0;
            let mut first = None;
            let mut updated = 0;
            for id in ids {
                let before = changes.len();
                if let Err(error) = self
                    .apply_workflow(prefs, id, &flow, until, &mut changes)
                    .await
                {
                    failed += 1;
                    first.get_or_insert(error);
                }
                if before != changes.len() {
                    updated += 1;
                }
            }
            self.workflow_busy.try_set(false);
            if !changes.is_empty() {
                let changes = Rc::new(changes);
                let done = nsh_core::t!("workflow.done", name = flow.name, count = updated);
                self.notifications()
                    .offer_undo(done, move || self.undo_workflow(Rc::clone(&changes)));
            } else if first.is_none() {
                self.notifications()
                    .done(nsh_core::t!("workflow.unchanged"));
            }
            if let Some(error) = first {
                self.report_for(
                    "workflow.failed",
                    nsh_core::t!("workflow.failed_count", count = failed).into(),
                    error,
                );
            }
        });
    }

    fn undo_workflow(self, changes: Rc<Vec<Completed>>) {
        self.run_operation(async move {
            let mut moves = Vec::new();
            let mut failure = None;
            for done in changes.iter().rev() {
                let id = done.id;
                let result = match done.step {
                    Step::Flags { read, star } => {
                        self.set_flags(
                            id,
                            FlagChange {
                                seen: read.then_some(false),
                                flagged: star.then_some(false),
                                ..FlagChange::default()
                            },
                        )
                        .await
                    }
                    Step::Tag(tag) => self.set_tags(vec![id], Vec::new(), vec![tag]).await,
                    Step::Pin => self.set_pinned(vec![id], false).await,
                    Step::Aside => self.set_aside(vec![id], false).await,
                    Step::Snooze { before, until } => match self.message_summary(id).await {
                        Ok(row) if row.snoozed_until == Some(until) => {
                            self.snooze(vec![id], before).await
                        }
                        Ok(_) => Ok(()),
                        Err(error) => Err(error),
                    },
                    Step::Archive(to) => {
                        moves.push(Moved {
                            message: id,
                            from: done.source,
                            to,
                            junk_keywords: None,
                        });
                        Ok(())
                    }
                };
                if let Err(error) = result {
                    failure.get_or_insert(error);
                }
            }
            if !moves.is_empty() {
                self.undo_move(&MoveReceipt {
                    moves,
                    kind: MoveKind::Archived,
                });
            }
            if let Some(problem) = failure {
                self.report("workflow.undo_failed", problem);
            }
        });
    }
}
