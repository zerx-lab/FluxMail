//! The people invited to this occurrence, including any replacement list.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{
    AccountId, CalendarOccurrence, Correspondent, Participant, ParticipantRole, ParticipationStatus,
};

use super::clean;
use crate::{
    pages::calendar::moves,
    recipient::{mailbox_key, recipient_address},
    store::ComposeSender,
};

#[derive(Clone, PartialEq)]
pub(super) struct Person {
    pub(super) mail: Correspondent,
    organizer: bool,
    status: Option<ParticipationStatus>,
    observer: bool,
    optional: bool,
    own: bool,
    awaiting: bool,
}

impl Person {
    pub(super) fn external_organizer(&self) -> bool {
        self.organizer && !self.own
    }

    pub(super) fn can_check_in(&self) -> bool {
        self.awaiting && !self.own
    }

    pub(super) fn can_propose(&self) -> bool {
        self.own
            && !self.organizer
            && !self.observer
            && matches!(
                self.status,
                Some(
                    ParticipationStatus::Accepted
                        | ParticipationStatus::Tentative
                        | ParticipationStatus::NeedsAction
                )
            )
    }

    pub(super) fn suggested(&self) -> bool {
        !self.own
            && !self.observer
            && !matches!(
                self.status,
                Some(ParticipationStatus::Declined | ParticipationStatus::Delegated)
            )
    }

    pub(super) fn can_invite(&self) -> bool {
        !self.own
    }

    pub(super) fn suggest_invite(&self) -> bool {
        !self.organizer && self.suggested()
    }

    /// A separate request starts with unanswered guests. The old organizer
    /// becomes a guest only when explicitly chosen.
    pub(super) fn guest(&self) -> Option<Participant> {
        self.can_invite().then(|| Participant {
            address: self.mail.address.clone(),
            name: self.mail.name.clone(),
            role: if self.optional {
                ParticipantRole::Optional
            } else {
                ParticipantRole::Required
            },
            status: ParticipationStatus::NeedsAction,
            rsvp: true,
        })
    }

    pub(super) fn detail(&self, invite: bool) -> String {
        let mut labels = Vec::new();
        if let Some(name) = self.mail.name.as_ref() {
            labels.push(name.clone());
        }
        if self.organizer {
            labels.push(nsh_core::t!(if invite {
                "calendar.team.invite.previous_organizer"
            } else {
                "mail.reader.invitation.organizer"
            }));
        }
        if self.own {
            labels.push(nsh_core::t!("calendar.team.you"));
        }
        if self.observer {
            labels.push(nsh_core::t!("calendar.team.observer"));
        }
        if invite && self.can_invite() {
            labels.push(nsh_core::t!(if self.optional {
                "calendar.team.roster.optional"
            } else {
                "calendar.team.roster.required"
            }));
        }
        if let Some(status) = self
            .status
            .filter(|s| !invite || *s != ParticipationStatus::NeedsAction)
        {
            let response = nsh_core::t!(moves::status_key(status));
            labels.push(if invite {
                nsh_core::t!("calendar.team.invite.response", status = response)
            } else {
                response
            });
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
        let Some(key) = mailbox_key(address.as_str()) else {
            invalid += 1;
            continue;
        };
        let observer = !organizer && person.role == ParticipantRole::NonParticipant;
        let optional = observer || person.role == ParticipantRole::Optional;
        let awaiting = !organizer
            && person.rsvp
            && person.status == ParticipationStatus::NeedsAction
            && matches!(
                person.role,
                ParticipantRole::Required | ParticipantRole::Optional
            );
        if let Some(existing) = by_address.get(&key).and_then(|i| people.get_mut(*i)) {
            // The organizer may also be listed as an attendee. When copies
            // disagree about a decline, do not opt that person back in.
            if existing.status.is_none() || person.status == ParticipationStatus::Declined {
                existing.status = Some(person.status);
            }
            existing.observer |= observer;
            existing.optional |= optional;
            // A conflicting duplicate must never erase evidence of a reply.
            existing.awaiting &= awaiting;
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
            optional,
            own: mine,
            awaiting,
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
    let invited: HashSet<_> = people
        .iter()
        .filter(|person| person.own)
        .filter_map(|person| mailbox_key(&person.mail.address))
        .collect();
    let mut matches = senders.iter().enumerate().filter(|(_, sender)| {
        account.is_none_or(|id| id == sender.account)
            && mailbox_key(&sender.address).is_some_and(|key| invited.contains(&key))
    });
    match (matches.next(), matches.next()) {
        (Some((index, _)), None) => Some(index),
        (None, _) if account.is_none() && senders.len() == 1 => Some(0),
        _ => None,
    }
}
