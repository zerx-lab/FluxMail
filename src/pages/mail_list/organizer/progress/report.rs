//! A week includes mail, deadlines and explicitly recorded status changes.
//! Only a complete, stable traversal may become an output snapshot.

use std::collections::HashSet;
use std::rc::Rc;

use fluxmail_proto::{
    AccountId, MessageId, OrganizerCursor, OrganizerItem, OrganizerPage, OrganizerQuery,
    OrganizerView, TaskFilter,
};
use jiff::{Span, civil::Date, tz::TimeZone};

use super::super::{export, handoff, model, steps};
use crate::{
    pages::records,
    store::{ComposeSender, Message, Store, task_views::MailboxKey},
    ui,
};

pub(super) const CHANGED: Message = Message::Label("organizer.team.progress_changed");
const INCOMPLETE: Message = Message::Label("organizer.team.progress_incomplete");
const LIMIT: u32 = 500;
/// Local preview indexing and other mailboxes can update several times
/// while opening a report. Never keep the dialog waiting indefinitely.
const MAX_RECHECKS: u8 = 4;

#[derive(Clone, PartialEq)]
pub(super) struct Week {
    first: Date,
    last: Date,
    start: i64,
    end: i64,
    zone: TimeZone,
}

impl Week {
    pub(super) fn from(day: Date, previous: bool, zone: TimeZone) -> Option<Self> {
        let offset =
            i32::from(day.weekday().to_monday_zero_offset()) + if previous { 7 } else { 0 };
        let first = day.checked_sub(Span::new().days(offset)).ok()?;
        let next = first.checked_add(Span::new().days(7)).ok()?;
        let midnight = |date: Date| {
            let at = date.at(0, 0, 0, 0).to_zoned_datetime(zone.clone()).ok()?;
            Some(at.timestamp().as_second())
        };
        Some(Self {
            first,
            last: next.yesterday().ok()?,
            start: midnight(first)?,
            end: midnight(next)?,
            zone,
        })
    }

    pub(super) fn label(&self) -> String {
        format!("{} – {}", self.first, self.last)
    }

    fn dates(&self, row: &OrganizerItem) -> (bool, bool) {
        let range = self.start..self.end;
        (
            range.contains(&row.message.date),
            model::task(row).1.is_some_and(|due| range.contains(&due)),
        )
    }

    fn activity(&self, row: &OrganizerItem) -> Activity {
        let mut result = Activity::default();
        let Some(task) = &row.record.task else {
            return result;
        };
        result.unknown = task.status == fluxmail_proto::TaskStatus::Done
            && !task.activity.iter().any(|event| event.done);
        for event in &task.activity {
            if !(self.start..self.end).contains(&event.at) {
                continue;
            }
            if let Ok(at) = jiff::Timestamp::from_second(event.at) {
                let text = at
                    .to_zoned_datetime(self.zone.clone())
                    .strftime("%Y-%m-%d %H:%M %:z")
                    .to_string();
                if event.done {
                    result.completed.push(text);
                } else {
                    result.reopened.push(text);
                }
            }
        }
        result
    }
}

#[derive(Default, PartialEq, Debug)]
struct Activity {
    completed: Vec<String>,
    reopened: Vec<String>,
    unknown: bool,
}

impl Activity {
    fn columns(&self) -> [String; 2] {
        [
            if self.unknown {
                nsh_core::t!("office.week.unknown")
            } else {
                self.completed.join(" · ")
            },
            self.reopened.join(" · "),
        ]
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Report {
    pub(super) account: AccountId,
    pub(super) key: MailboxKey,
    pub(super) project: String,
    pub(super) person: Option<String>,
    pub(super) week: Week,
}

impl Report {
    pub(super) fn available(&self, store: Store) -> bool {
        store.task_scope(self.account).as_ref() == Some(&self.key)
            && self.week.zone == ui::local_zone()
    }

    fn query(&self) -> OrganizerQuery {
        OrganizerQuery {
            account: Some(self.account),
            view: OrganizerView::TeamTasks {
                filter: TaskFilter::Week {
                    start: self.week.start,
                    end: self.week.end,
                },
                project: Some(self.project.clone()),
                person: self.person.clone(),
            },
            text: String::new(),
            dated: None,
            after: None,
            // A report is independent of the 50-row list selection. Ask
            // for its full bound in one read, avoiding repeated full counts.
            limit: LIMIT,
        }
    }

    pub(super) async fn load(
        &self,
        store: Store,
        sender: Option<&ComposeSender>,
    ) -> Result<Rc<Vec<OrganizerItem>>, Message> {
        let mut revision = store.mail_revision();
        let mut query = self.query();
        let mut read = Read::default();
        if !self.available(store) {
            return Err(CHANGED);
        }
        loop {
            let page = store.organizer_page(query.clone()).await;
            if let Some(sender) = sender
                && page.as_ref().is_ok_and(|page| page.next.is_none())
                && !handoff::senders(store, self.account)
                    .await?
                    .contains(sender)
            {
                return Err(Message::Label("organizer.team.progress_sender_changed"));
            }
            if !self.available(store) {
                return Err(CHANGED);
            }
            let now = store.mail_revision();
            match read.accept(self, page, now != revision)? {
                Step::Next(cursor) => query.after = Some(cursor),
                Step::Verify => {
                    query.after = None;
                    revision = now;
                }
                Step::Complete => return Ok(Rc::new(read.pages.items)),
            }
        }
    }

    pub(super) fn subject(&self) -> String {
        nsh_core::t!(
            "organizer.team.progress_subject",
            project = handoff::line(&self.project),
            period = self.week.label()
        )
    }

    pub(super) fn preview(&self, rows: &[OrganizerItem], include: handoff::Include) -> Preview {
        let mut mail = 0;
        let mut due = 0;
        let mut completed = 0;
        let mut reopened = 0;
        let (status, mut items) = handoff::checklist(rows, include);
        for (row, item) in rows.iter().zip(&mut items) {
            let (dated, deadline) = self.week.dates(row);
            mail += usize::from(dated);
            due += usize::from(deadline);
            let activity = self.week.activity(row);
            completed += usize::from(!activity.completed.is_empty());
            reopened += usize::from(!activity.reopened.is_empty());
            let [done, reopened_at] = activity.columns();
            for (key, times) in [
                ("office.week.completed", done),
                ("office.week.reopened", reopened_at),
            ] {
                if !times.is_empty() {
                    item.push_str("\n    ");
                    item.push_str(&nsh_core::t!(key, times = times));
                }
            }
        }
        let mut header = vec![self.subject()];
        if let Some(name) = &self.person {
            header.push(nsh_core::t!(
                "organizer.team.person_line",
                person = handoff::line(name)
            ));
        }
        header.push(nsh_core::t!(
            "organizer.team.progress_summary",
            count = rows.len(),
            mail = mail,
            due = due
        ));
        header.push(status);
        header.push(nsh_core::t!(
            "office.week.count",
            completed = completed,
            reopened = reopened
        ));
        header.push(nsh_core::t!("organizer.team.progress_status"));
        Preview {
            header: header.join("\n"),
            items,
        }
    }

    pub(super) fn csv(
        &self,
        rows: &[OrganizerItem],
        include: handoff::Include,
    ) -> Result<Vec<u8>, Message> {
        let mut writer = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer(vec![0xef, 0xbb, 0xbf]);
        let failed = |error: csv::Error| Message::Internal(error.to_string());
        let mut columns = vec![
            "organizer.team.progress_period",
            "organizer.team.project",
            "organizer.team.person",
            "mail.smart.subject",
            "organizer.csv.date",
            "organizer.team.progress_csv_due",
            "organizer.team.progress_basis",
            "organizer.team.progress_csv_status",
        ];
        if include.notes {
            columns.push("organizer.note");
        }
        if include.actions {
            columns.extend(steps::COLUMNS);
        }
        columns.extend(["office.week.done_column", "office.week.reopen_column"]);
        writer
            .write_record(columns.into_iter().map(|key| nsh_core::t!(key)))
            .map_err(failed)?;
        for row in rows {
            let task = row.record.task.as_ref().ok_or(CHANGED)?;
            let (status, due) = model::task(row);
            let basis = match self.week.dates(row) {
                (true, true) => "organizer.team.progress_both",
                (true, false) => "organizer.csv.date",
                (false, true) => "organizer.team.progress_csv_due",
                (false, false) if task.active_during(self.week.start, self.week.end) => {
                    "office.week.change"
                }
                (false, false) => return Err(CHANGED),
            };
            let mut fields = vec![
                self.week.label(),
                handoff::line(&task.project),
                handoff::line(&task.person),
                handoff::line(&row.message.subject),
                records::date_text(row.message.date),
                due.map(records::date_text).unwrap_or_default(),
                nsh_core::t!(basis),
                nsh_core::t!(records::task_label(status)),
            ];
            if include.notes {
                fields.push(handoff::line(&task.note));
            }
            if include.actions {
                fields.extend(steps::fields(Some(task)));
            }
            fields.extend(self.week.activity(row).columns());
            writer
                .write_record(fields.into_iter().map(export::cell))
                .map_err(failed)?;
        }
        writer
            .into_inner()
            .map_err(|error| Message::Internal(error.to_string()))
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Preview {
    pub(super) header: String,
    pub(super) items: Vec<String>,
}

impl Preview {
    pub(super) fn text(&self) -> String {
        format!("{}\n\n{}", self.header, self.items.join("\n\n"))
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Next(OrganizerCursor),
    Verify,
    Complete,
}

/// The report includes every row in the reviewed order, even when the
/// preview list is virtualized. Never append new actions on a re-read.
pub(super) fn same_rows(reviewed: &[OrganizerItem], latest: &[OrganizerItem]) -> bool {
    reviewed.len() == latest.len()
        && reviewed
            .iter()
            .zip(latest)
            .all(|(old, new)| model::same_record(old, new))
}

#[derive(Default)]
struct Read {
    pages: Pages,
    verify: Option<Vec<OrganizerItem>>,
    rechecks: u8,
}

impl Read {
    fn accept(
        &mut self,
        report: &Report,
        result: Result<OrganizerPage, Message>,
        changed: bool,
    ) -> Result<Step, Message> {
        let continuing = self.pages.total.is_some();
        let next = self.pages.accept(report, result)?;
        // A global update may be unrelated. Only restart a complete
        // atomic read, compare every revision, and still require a
        // final stable read. Never splice pages across revisions.
        if changed && (continuing || next.is_some() || self.rechecks == MAX_RECHECKS) {
            return Err(CHANGED);
        }
        if let Some(cursor) = next {
            return Ok(Step::Next(cursor));
        }
        if self
            .verify
            .as_ref()
            .is_some_and(|prior| !same_rows(prior, &self.pages.items))
        {
            return Err(CHANGED);
        }
        if changed {
            self.verify = Some(std::mem::take(&mut self.pages).items);
            self.rechecks += 1;
            return Ok(Step::Verify);
        }
        Ok(Step::Complete)
    }
}

#[derive(Default)]
struct Pages {
    total: Option<u32>,
    ids: HashSet<MessageId>,
    items: Vec<OrganizerItem>,
}

impl Pages {
    fn accept(
        &mut self,
        report: &Report,
        result: Result<OrganizerPage, Message>,
    ) -> Result<Option<OrganizerCursor>, Message> {
        let page = result.map_err(|_| INCOMPLETE)?;
        if page.rows > LIMIT {
            return Err(Message::Invalid(nsh_core::t!(
                "organizer.team.progress_limit",
                count = page.rows,
                limit = LIMIT
            )));
        }
        if *self.total.get_or_insert(page.rows) != page.rows
            || page.messages != page.rows
            || (page.items.is_empty() && (page.rows != 0 || page.next.is_some()))
        {
            return Err(INCOMPLETE);
        }
        for row in page.items {
            let task = row.record.task.as_ref().ok_or(CHANGED)?;
            if row.message.account != report.account
                || !task.project.eq_ignore_ascii_case(&report.project)
                || report
                    .person
                    .as_ref()
                    .is_some_and(|name| !task.person.eq_ignore_ascii_case(name))
                || (report.week.dates(&row) == (false, false)
                    && !task.active_during(report.week.start, report.week.end))
                || !self.ids.insert(row.message.id)
                || self.items.last().is_some_and(|last| {
                    (row.message.date, row.message.id) >= (last.message.date, last.message.id)
                })
            {
                return Err(CHANGED);
            }
            self.items.push(row);
        }
        let count = u32::try_from(self.items.len()).map_err(|_| INCOMPLETE)?;
        match page.next {
            Some(cursor) => {
                let last = self.items.last().ok_or(INCOMPLETE)?;
                if count >= page.rows
                    || cursor.id != last.message.id
                    || cursor.rank != last.message.date
                {
                    return Err(INCOMPLETE);
                }
            }
            None if count != page.rows => return Err(INCOMPLETE),
            None => {}
        }
        Ok(page.next)
    }
}

#[cfg(test)]
mod tests;
