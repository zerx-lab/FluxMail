//! The people invited to this occurrence, including any replacement list.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{
    AccountId, CalendarOccurrence, Correspondent, ParticipantRole, ParticipationStatus,
};

use super::clean;
use crate::{pages::calendar::moves, recipient::recipient_address, store::ComposeSender};

#[derive(Clone, PartialEq)]
pub(super) struct Person {
    pub(super) mail: Correspondent,
    organizer: bool,
    status: Option<ParticipationStatus>,
    observer: bool,
    own: bool,
}

impl Person {
    pub(super) fn suggested(&self) -> bool {
        !self.own
            && !self.observer
            && !matches!(
                self.status,
                Some(ParticipationStatus::Declined | ParticipationStatus::Delegated)
            )
    }

    pub(super) fn detail(&self) -> String {
        let mut labels = Vec::new();
        if let Some(name) = self.mail.name.as_ref() {
            labels.push(name.clone());
        }
        if self.organizer {
            labels.push(nsh_core::t!("mail.reader.invitation.organizer"));
        }
        if self.own {
            labels.push(nsh_core::t!("calendar.team.you"));
        }
        if self.observer {
            labels.push(nsh_core::t!("calendar.team.observer"));
        }
        if let Some(status) = self.status {
            labels.push(nsh_core::t!(moves::status_key(status)));
        }
        labels.join(" · ")
    }
}

#[derive(PartialEq)]
pub(super) struct Roster {
    pub(super) people: Vec<Person>,
    pub(super) invalid: usize,
}

pub(super) fn roster(event: &CalendarOccurrence, own: &HashSet<String>) -> Roster {
    let mut people = Vec::<Person>::new();
    let mut by_address = HashMap::<String, usize>::new();
    let mut invalid = 0;
    let organizer = event.organizer.iter().map(|who| (who, true));
    let attendees = event.attendees.iter().map(|who| (who, false));
    for (person, organizer) in organizer.chain(attendees) {
        let Some(address) = recipient_address(&person.address) else {
            invalid += 1;
            continue;
        };
        let key = address.as_str().to_lowercase();
        let observer = !organizer && person.role == ParticipantRole::NonParticipant;
        if let Some(existing) = by_address.get(&key).and_then(|i| people.get_mut(*i)) {
            // The organizer may also be listed as an attendee. When copies
            // disagree about a decline, do not opt that person back in.
            if existing.status.is_none() || person.status == ParticipationStatus::Declined {
                existing.status = Some(person.status);
            }
            existing.observer |= observer;
            continue;
        }
        let mine = own.contains(&key);
        by_address.insert(key, people.len());
        people.push(Person {
            mail: Correspondent {
                name: person
                    .name
                    .as_deref()
                    .map(clean)
                    .filter(|name| !name.is_empty()),
                address: address.into(),
            },
            organizer,
            status: (!organizer).then_some(person.status),
            observer,
            own: mine,
        });
    }
    Roster { people, invalid }
}

/// Do not silently replace an invitation's missing identity with the
/// currently open inbox. Only a unique match is chosen automatically.
pub(super) fn suggested_sender(
    senders: &[ComposeSender],
    account: Option<AccountId>,
    people: &[Person],
) -> Option<usize> {
    let mut matches = senders.iter().enumerate().filter(|(_, sender)| {
        account.is_none_or(|id| id == sender.account)
            && people.iter().any(|person| {
                person.own && person.mail.address.eq_ignore_ascii_case(&sender.address)
            })
    });
    match (matches.next(), matches.next()) {
        (Some((index, _)), None) => Some(index),
        (None, _) if account.is_none() && senders.len() == 1 => Some(0),
        _ => None,
    }
}
