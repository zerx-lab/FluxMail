//! Action items in a follow-up export or a reviewed handoff. Only the
//! current, local task contributes. A person's label never addresses mail.

use fluxmail_proto::{MailTask, OrganizerItem};

use super::{export, handoff};

pub(super) fn present(rows: &[OrganizerItem]) -> bool {
    rows.iter().any(|row| {
        row.record
            .task
            .as_ref()
            .is_some_and(|task| !task.steps.is_empty())
    })
}

/// One numbered line per action. Keep titles and owner labels on the
/// original line even when reading data written by an older version.
pub(super) fn details(task: &MailTask) -> String {
    let mut lines = Vec::with_capacity(task.steps.len());
    for (index, step) in task.steps.iter().enumerate() {
        let status = if step.done {
            "organizer.task.done"
        } else {
            "organizer.task.open"
        };
        let mut line = nsh_core::t!(
            "organizer.steps.item",
            number = index + 1,
            status = nsh_core::t!(status),
            title = handoff::line(&step.title)
        );
        let person = handoff::line(&step.person);
        if !person.is_empty() {
            line.push_str(" · ");
            line.push_str(&nsh_core::t!(
                "organizer.team.action_owner_line",
                owner = person
            ));
        }
        // The action's deadline belongs with the shared work. A local
        // alarm is a private preference and never appears in a handoff.
        let time = export::date_time(step.due);
        if !time.is_empty() {
            line.push_str(" · ");
            line.push_str(&nsh_core::t!("office.step_time.triage_due", time = time));
        }
        lines.push(line);
    }
    lines.join("\n")
}

pub(super) const COLUMNS: [&str; 3] = [
    "organizer.steps.csv_done",
    "organizer.steps.csv_total",
    "organizer.steps.csv_details",
];

pub(super) fn fields(task: Option<&MailTask>) -> [String; 3] {
    match task {
        Some(task) if !task.steps.is_empty() => [
            task.completed_steps().to_string(),
            task.steps.len().to_string(),
            details(task),
        ],
        _ => Default::default(),
    }
}
