//! A personal review register, never a shared approval system. Only the
//! current version accepts a decision. Both ends of the evidence link are
//! checked in the same storage critical section as the record write.
use super::{Engine, Error, validate};
use crate::{Storage, engine::reminders};
use fluxmail_proto::{
    Event, MailTask, MailboxRole, MessageId, MessageRecord, ReviewDecision, ReviewEdit,
    ReviewPerson, ReviewRegister, ReviewVersion, TaskStatus, TaskStep,
};
use std::collections::{HashMap, HashSet};

fn invalid() -> Error {
    Error::InvalidRecord("check the version, reviewers and supporting mail".to_owned())
}

pub(super) fn validate_versions(versions: &[ReviewVersion]) -> Result<(), Error> {
    let legal = |at: i64| (-62_135_596_800..=253_402_300_799).contains(&at);
    if versions.len() > ReviewVersion::MAX_VERSIONS {
        return Err(invalid());
    }
    let mut names = HashSet::new();
    let mut evidence = HashSet::new();
    for version in versions {
        if !legal(version.started_at)
            || !MailTask::valid_label(&version.name)
            || !TaskStep::has_visible_text(&version.name)
            || version.name.chars().count() > ReviewVersion::MAX_NAME
            || !names.insert(version.name.to_lowercase())
            || version.people.is_empty()
            || version.people.len() > ReviewVersion::MAX_PEOPLE
            || !reminders::valid_required(
                &version
                    .people
                    .iter()
                    .map(|p| p.address.clone())
                    .collect::<Vec<_>>(),
            )
        {
            return Err(invalid());
        }
        for person in &version.people {
            match (&person.evidence, person.recorded_at) {
                (None, None) if person.decision == ReviewDecision::Pending => {}
                (Some(source), Some(at))
                    if person.decision != ReviewDecision::Pending
                        && legal(at)
                        && legal(source.date)
                        && !source.rfc_id.is_empty()
                        && source.rfc_id.len() <= 998
                        && !source.rfc_id.chars().any(char::is_control)
                        && evidence.insert(&source.rfc_id) => {}
                _ => return Err(invalid()),
            }
        }
    }
    Ok(())
}

fn register(
    storage: &dyn Storage,
    message: MessageId,
    record: &MessageRecord,
) -> Result<ReviewRegister, Error> {
    let sent = storage
        .summaries(&[message])?
        .into_iter()
        .next()
        .ok_or(Error::MessageNotFound(message))?;
    if !storage
        .mailbox(sent.mailbox)?
        .is_some_and(|folder| folder.mailbox.role == MailboxRole::Sent)
        || sent.flags.draft
    {
        return Err(Error::RecordChanged);
    }
    let mut sources = Vec::new();
    let visible = reminders::with_evidence(storage, &sent, Some(&mut sources))?;
    // A single answer in Inbox and All Mail is one possible proof.
    // Keep a stable local row only when both the server identity and
    // the full evidence match. A reused Message-ID remains ambiguous.
    let mut groups = HashMap::new();
    for mail in &sources {
        groups
            .entry(&mail.key.rfc_id)
            .or_insert_with(Vec::new)
            .push(mail);
    }
    let mut keep = HashSet::new();
    for group in groups.into_values() {
        let Some((first, others)) = group.split_first() else {
            continue;
        };
        if !others.is_empty() {
            let labels: HashSet<_> = storage
                .message_copies(first.message)?
                .into_iter()
                .map(|copy| copy.id)
                .collect();
            if others.iter().any(|other| {
                other.key != first.key
                    || other.sender != first.sender
                    || !labels.contains(&other.message)
            }) {
                continue;
            }
        }
        keep.insert(first.message);
    }
    sources.retain(|mail| keep.contains(&mail.message));
    sources.reverse();
    Ok(ReviewRegister {
        message,
        account: sent.account,
        complete: record
            .task
            .as_ref()
            .is_some_and(|task| task.status == TaskStatus::Done),
        versions: record
            .task
            .as_ref()
            .map(|task| task.reviews.clone())
            .unwrap_or_default(),
        eligible: visible
            .recipients
            .into_iter()
            .map(|who| who.address)
            .collect(),
        sources,
    })
}

fn apply(
    task: &mut MailTask,
    view: &ReviewRegister,
    change: ReviewEdit,
    now: i64,
) -> Result<(), Error> {
    if view.complete {
        return Err(invalid());
    }
    match change {
        ReviewEdit::Start { name, people } => {
            if people
                .iter()
                .any(|address| !view.eligible.contains(address))
            {
                return Err(invalid());
            }
            task.reviews.push(ReviewVersion {
                name,
                started_at: now,
                people: people
                    .into_iter()
                    .map(|address| ReviewPerson {
                        address,
                        decision: ReviewDecision::Pending,
                        evidence: None,
                        recorded_at: None,
                    })
                    .collect(),
            });
        }
        ReviewEdit::Record {
            address,
            decision,
            source,
        } => {
            let source = view
                .sources
                .iter()
                .find(|mail| mail.sender == address && mail.message == source)
                .ok_or(Error::RecordChanged)?;
            let person = task
                .reviews
                .last_mut()
                .and_then(|version| {
                    version
                        .people
                        .iter_mut()
                        .find(|person| person.address == address)
                })
                .ok_or_else(invalid)?;
            person.decision = decision;
            person.evidence = Some(source.key.clone());
            person.recorded_at = Some(now);
        }
    }
    validate_versions(&task.reviews)
}

impl Engine {
    pub(in crate::engine) fn review_register(
        &self,
        message: MessageId,
    ) -> Result<ReviewRegister, Error> {
        let storage = self.shared.lock()?;
        let record = storage
            .message_record(message)?
            .ok_or(Error::MessageNotFound(message))?;
        register(&*storage, message, &record)
    }

    pub(in crate::engine) fn save_mail_review(
        &self,
        expected: &ReviewRegister,
        change: ReviewEdit,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let id = expected.message;
        let mut record = storage
            .message_record(id)?
            .ok_or(Error::MessageNotFound(id))?;
        let current = register(&*storage, id, &record)?;
        if current != *expected {
            return Err(Error::RecordChanged);
        }
        let task = record.task.get_or_insert_with(|| MailTask {
            status: TaskStatus::Waiting,
            ..Default::default()
        });
        apply(task, &current, change, self.shared.clock.now())?;
        validate(&record)?;
        crate::ops::ensure_durable(&*storage, &[id])?;
        if !storage.set_message_record(id, &record)? {
            return Err(Error::MessageNotFound(id));
        }
        storage.publish(Event::MessageRecordChanged { message: id });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        NewMessage, ThreadLinks,
        testing::{Fixture, manual_sync, person},
    };
    use fluxmail_proto::{Command, Query, Response};

    #[test]
    fn decisions_are_explicit_bound_to_one_person_and_cannot_carry_forward_to_a_new_version() {
        let fx = Fixture::new();
        fx.clock.set(1000);
        let account = fx.account("ada@example.org").id;
        let sent = fx
            .storage
            .seed_mailbox(account, "Sent", MailboxRole::Sent, 1);
        let inbox = fx
            .storage
            .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
        let mut db = fx.storage.clone();
        let message = db
            .insert_messages(
                sent,
                vec![NewMessage {
                    uid: 1,
                    date: 800,
                    from: Some(person(None, "ada@example.org")),
                    to: vec![
                        person(None, "jo@example.org"),
                        person(None, "lin@example.org"),
                    ],
                    bcc: vec![person(None, "blind@example.org")],
                    links: ThreadLinks {
                        message_id: Some("request@example.org".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                }],
            )
            .unwrap()
            .added[0]
            .id;
        let proof=db.insert_messages(inbox,vec![NewMessage{
            uid:1,date:900,from:Some(person(None,"jo@example.org")),
            raw:Some(b"From: jo@example.org\r\nMessage-ID: <proof@example.org>\r\nIn-Reply-To: <request@example.org>\r\n\r\nApproved.".to_vec()),
            links:ThreadLinks{message_id:Some("proof@example.org".into()),in_reply_to:vec!["request@example.org".into()],..Default::default()},
            ..Default::default()
        }]).unwrap().added[0].id;
        let engine = Engine::new(fx.services(), manual_sync(50));
        let get = || {
            let Response::ReviewRegister(view) =
                engine.query(Query::ReviewRegister(message)).unwrap()
            else {
                panic!("register")
            };
            view
        };
        let save = |shown, change| {
            engine.execute(Command::SaveMailReview {
                expected: Box::new(shown),
                change,
            })
        };
        let start = |name: &str, who: &str| ReviewEdit::Start {
            name: name.to_owned(),
            people: vec![who.to_owned(), "lin@example.org".into()],
        };
        let approve = |name: &str| ReviewEdit::Record {
            address: name.to_owned(),
            decision: ReviewDecision::Approved,
            source: proof,
        };
        assert!(save(get(), start("V1", "blind@example.org")).is_err());
        save(get(), start("V2", "jo@example.org")).unwrap();
        let old = get();
        assert_eq!(old.versions[0].people[0].decision, ReviewDecision::Pending);
        assert!(save(get(), approve("lin@example.org")).is_err());
        save(get(), approve("jo@example.org")).unwrap();
        assert!(matches!(
            save(old, start("V3", "jo@example.org")),
            Err(Error::RecordChanged)
        ));
        assert!(save(get(), start("v2", "jo@example.org")).is_err());
        save(get(), start("V3", "jo@example.org")).unwrap();
        assert!(save(get(), approve("jo@example.org")).is_err());
        let versions = get().versions;
        assert_eq!(versions[0].people[0].decision, ReviewDecision::Approved);
        assert_eq!(versions[0].people[0].recorded_at, Some(1000));
        assert_eq!(versions[1].people[0].decision, ReviewDecision::Pending);
        assert_eq!(versions[1].people[0].evidence, None);
        assert!(db.outbox(None).unwrap().is_empty());
    }
}
