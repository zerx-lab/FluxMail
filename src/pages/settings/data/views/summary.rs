//! Show the original, unresolved criteria. A date label like "Today" is
//! deliberately not a timestamp captured on the previous computer.
use fluxmail_proto::{AttachmentCategory, AttachmentOrder};
use nsh_core::t;

use super::{Choice, Target, View};
use crate::{
    attachment_search::{Direction, Period},
    mail_security::{has_review_codes, review_text},
    store::task_views,
};

pub(super) fn mailbox(target: &Target) -> String {
    let Target::Mailbox(value) = target else {
        return t!("data.views.all");
    };
    super::super::portable_mailbox(value)
}

pub(super) fn title(view: &View) -> String {
    let key = match view {
        View::Task(_) => "data.views.task",
        View::Attachment(_) => "data.views.filter",
    };
    t!(key, name = review_text(view.name()))
}

pub(super) fn uses_codes(choice: &Choice) -> bool {
    fn marked(view: &View) -> bool {
        has_review_codes(view.name())
            || match view {
                View::Task(task) => {
                    let f = &task.filters;
                    [&f.owner, &f.person, &f.project]
                        .into_iter()
                        .any(|value| value.as_deref().is_some_and(has_review_codes))
                        || has_review_codes(&f.text)
                }
                View::Attachment(file) => has_review_codes(&file.filters.query),
            }
    }
    marked(&choice.view) || choice.previous.as_ref().is_some_and(marked)
}

pub(super) fn status(choice: &Choice, importing: bool) -> String {
    if let Some(problem) = choice.problem {
        return t!(problem);
    }
    t!(if !importing {
        "data.views.inspect"
    } else if choice.unchanged() {
        "data.views.same"
    } else if choice.previous.is_some() {
        "data.views.conflict"
    } else {
        "data.views.new"
    })
}

pub(super) fn describe(view: &View) -> String {
    match view {
        View::Task(p) => task(&p.filters).join(" · "),
        View::Attachment(p) => attachment(&p.filters, false),
    }
}

pub(super) fn detail(view: &View) -> String {
    match view {
        View::Task(p) => task(&p.filters).join("\n"),
        View::Attachment(p) => attachment(&p.filters, true),
    }
}

fn task(filters: &task_views::Filters) -> Vec<String> {
    use task_views::Period::*;
    let key = match filters.period {
        Active => "organizer.active",
        OpenSteps => "office.step_filter.open",
        UnassignedSteps => "office.step_filter.unassigned",
        Overdue => "organizer.overdue",
        Today => "organizer.deadline.today",
        Future => "organizer.deadline.future",
        Undated => "organizer.deadline.undated",
        Waiting => "organizer.task.waiting",
        Deferred => "organizer.deferred",
        Starred => "mail.smart.starred",
        Done => "organizer.task.done",
    };
    let mut labels = vec![t!(key)];
    if let Some(owner) = &filters.owner {
        labels.push(t!(
            "organizer.team.step_owner_line",
            owner = review_text(owner)
        ));
    }
    if let Some(project) = &filters.project {
        labels.push(if project.is_empty() {
            t!("organizer.team.no_project")
        } else {
            t!(
                "organizer.team.project_line",
                project = review_text(project)
            )
        });
    }
    if let Some(person) = &filters.person {
        labels.push(if person.is_empty() {
            t!("organizer.team.no_person")
        } else {
            t!("organizer.team.person_line", person = review_text(person))
        });
    }
    if !filters.text.is_empty() {
        labels.push(t!(
            "organizer.team.views_search",
            text = review_text(&filters.text)
        ));
    }
    labels
}

fn attachment(filters: &crate::attachment_search::Filters, detailed: bool) -> String {
    let mut labels = Vec::new();
    if filters.recent {
        labels.push(t!("attachment_filter.recent"));
    }
    for key in [
        match filters.kind {
            AttachmentCategory::All => "attachments.all",
            AttachmentCategory::Document => "attachments.documents",
            AttachmentCategory::Image => "attachments.images",
            AttachmentCategory::Archive => "attachments.archives",
            AttachmentCategory::Other => "attachments.other",
        },
        match filters.direction {
            Direction::All => "attachments.both",
            Direction::Received => "attachments.received",
            Direction::Sent => "attachments.sent",
        },
        match filters.period {
            Period::All => "attachments.any_time",
            Period::Week => "attachments.week",
            Period::Today => "attachments.today",
            Period::Month => "attachments.month",
        },
        match filters.sort {
            AttachmentOrder::Largest => "attachments.largest",
            AttachmentOrder::Smallest => "attachments.smallest",
            AttachmentOrder::Newest => "attachments.newest",
            AttachmentOrder::Oldest => "attachments.oldest",
        },
    ] {
        labels.push(t!(key));
    }
    let options = labels.join(" · ");
    if filters.query.is_empty() {
        return options;
    }
    // “Recent” and even “invoice · Recent” can be literal search terms.
    // Keep the list compact, but separate free text from the switches
    // whenever someone inspects or confirms a filter.
    let query = review_text(&filters.query);
    if detailed {
        let search = t!("organizer.team.views_search", text = query);
        format!("{search}\n{options}")
    } else {
        format!("{query} · {options}")
    }
}
