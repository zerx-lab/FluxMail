//! Share a mail's review details among all its actions. Do not search the
//! follow-up note, other actions or other versions of the same record.

use std::{collections::HashMap, rc::Rc};

use fluxmail_proto::{OrganizerItem, TaskStep};

use super::{handoff::line, labels, model};
use crate::{pages::records, ui};

#[derive(PartialEq)]
pub(super) struct Source {
    pub(super) index: usize,
    pub(super) subject: String,
    pub(super) details: String,
    pub(super) repeated: bool,
    pub(super) search: String,
}

pub(super) fn sources(rows: &[OrganizerItem]) -> Vec<Rc<Source>> {
    let mut counts = HashMap::<String, usize>::new();
    let subjects = rows
        .iter()
        .map(|row| {
            let mut subject = line(&model::title(row, false));
            if !TaskStep::has_visible_text(&subject) {
                subject = nsh_core::t!("mail.no_subject");
            }
            *counts.entry(subject.to_lowercase()).or_default() += 1;
            subject
        })
        .collect::<Vec<_>>();
    rows.iter()
        .zip(subjects)
        .enumerate()
        .map(|(index, (row, subject))| {
            let repeated = counts.get(&subject.to_lowercase()).is_some_and(|n| *n > 1);
            let mut parts = Vec::new();
            if let Some(project) = row.record.task.as_ref().and_then(labels::project) {
                parts.push(line(&project));
            }
            if let Some(due) = model::task(row).1 {
                let date = records::date_text(due);
                if !date.is_empty() {
                    parts.push(nsh_core::t!("organizer.due", date = date));
                }
            }
            // Identical weekly subjects are common. Keep the original source
            // number and date stable when search or a partial review hides peers.
            if repeated {
                let message = &row.message;
                let stamp = format!(
                    "{} {}",
                    records::date_text(message.date),
                    ui::brief_time(message.date)
                );
                parts.push(nsh_core::t!(
                    "office.triage.message",
                    number = index + 1,
                    time = stamp.trim()
                ));
                let sender = line(&model::sender(row));
                if !sender.is_empty() {
                    parts.push(sender);
                }
            }
            let details = parts.join(" · ");
            let search = format!("{subject}\n{details}").to_lowercase();
            Rc::new(Source {
                index,
                subject,
                details,
                repeated,
                search,
            })
        })
        .collect()
}
