//! Show the original, unresolved criteria. A date label like "Today" is
//! deliberately not a timestamp captured on the previous computer.
use fluxmail_proto::{AttachmentCategory, AttachmentOrder, TransferDelegate};
use nsh_core::t;

use super::{Choice, Target, View};
use crate::{
    attachment_search::{Direction, Period},
    mail_security::clean_invisible_text,
    store::task_views,
};

pub(super) fn mailbox(target: &Target) -> String {
    let Target::Mailbox(value) = target else {
        return t!("data.views.all");
    };
    let address = value.address.to_string();
    let mut label = address;
    if let Some(delegate) = &value.delegate {
        let target = match delegate {
            TransferDelegate::Jmap(id) => id.clone(),
            TransferDelegate::Graph(mail) => mail.to_string(),
        };
        label.push_str(" · ");
        label.push_str(&target);
    }
    clean_invisible_text(&label).replace(char::is_control, " ")
}

pub(super) fn title(view: &View) -> String {
    let key = match view {
        View::Task(_) => "data.views.task",
        View::Attachment(_) => "data.views.filter",
    };
    t!(key, name = clean_invisible_text(view.name()))
}

pub(super) fn status(choice: &Choice, importing: bool) -> String {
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
    let terms = match view {
        View::Task(p) => task(&p.filters),
        View::Attachment(p) => attachment(&p.filters),
    };
    clean_invisible_text(&terms.join(" · "))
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
        labels.push(t!("organizer.team.step_owner_line", owner = owner));
    }
    if let Some(project) = &filters.project {
        labels.push(if project.is_empty() {
            t!("organizer.team.no_project")
        } else {
            t!("organizer.team.project_line", project = project)
        });
    }
    if let Some(person) = &filters.person {
        labels.push(if person.is_empty() {
            t!("organizer.team.no_person")
        } else {
            t!("organizer.team.person_line", person = person)
        });
    }
    if !filters.text.is_empty() {
        labels.push(t!("organizer.team.views_search", text = &filters.text));
    }
    labels
}

fn attachment(filters: &crate::attachment_search::Filters) -> Vec<String> {
    let mut labels = Vec::new();
    if !filters.query.is_empty() {
        labels.push(filters.query.clone());
    }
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
    labels
}
