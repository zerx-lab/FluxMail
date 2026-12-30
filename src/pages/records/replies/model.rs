//! Visible envelopes and the local References/In-Reply-To tree are all
//! the evidence available. This says nothing about reading or delivery.

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use fluxmail_proto::{JunkState, MailboxId, MailboxRole, MessageId, MessageSummary, ThreadNode};

use crate::{
    recipient::mailbox_key,
    store::{ComposeSender, Message, Store},
};

pub(super) const CHANGED: Message = Message::Label("office.replies.changed");

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Arrival {
    pub id: MessageId,
    pub mailbox: MailboxId,
    pub date: i64,
    pub linked: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Person {
    pub address: String,
    pub carbon: bool,
    pub mail: Option<Arrival>,
}

#[derive(PartialEq, Eq)]
pub(super) struct Review {
    pub people: Vec<Person>,
    pub skipped: usize,
    pub sender: Option<ComposeSender>,
}

pub(super) fn eligible(store: Store, sent: &MessageSummary) -> bool {
    !(sent.to.is_empty() && sent.cc.is_empty())
        && !sent.flags.draft
        && !sent.phishing()
        && sent.junk_state() != JunkState::Junk
        && store.managed_folder(sent.mailbox).is_some_and(|folder| {
            folder.account == sent.account && folder.role == MailboxRole::Sent
        })
}

fn same_sent(old: &MessageSummary, now: &MessageSummary) -> bool {
    // Ignore incidental changes such as read state, pinning or a new tag.
    old.id == now.id
        && old.thread == now.thread
        && old.account == now.account
        && old.mailbox == now.mailbox
        && old.date == now.date
        && old.subject == now.subject
        && old.from == now.from
        && old.to == now.to
        && old.cc == now.cc
}

fn key(address: &str) -> Option<String> {
    if address.chars().any(char::is_control) {
        None
    } else {
        mailbox_key(address)
    }
}

pub(super) async fn load(store: Store, sent: Rc<MessageSummary>) -> Result<Rc<Review>, Message> {
    let accounts = store.accounts();
    let account = accounts
        .iter()
        .find(|a| a.id == sent.account)
        .ok_or(CHANGED)?;
    let identities = store.identities().await?;
    // An address for a second local account is still the same person's.
    // Never offer the user's other identities as reviewers.
    let mut own: HashSet<_> = identities
        .iter()
        .filter_map(|identity| key(identity.address.as_str()))
        .chain(
            accounts
                .iter()
                .filter_map(|account| key(account.address.as_str())),
        )
        .collect();
    let from = sent.from.as_ref().and_then(|from| key(&from.address));
    own.extend(from.clone());
    let mut matching = identities.iter().filter(|sender| {
        account.settings.is_some()
            && sender.account == sent.account
            && from.is_some()
            && key(sender.address.as_str()) == from
    });
    let sender = matching
        .next()
        .filter(|_| matching.next().is_none())
        .map(|identity| ComposeSender {
            account: sent.account,
            mailbox: store.sender_epoch(sent.account),
            identity: identity.id,
            address: identity.address.as_str().to_owned().into(),
        });
    let nodes = store.local_thread(sent.thread).await?;
    let origin = nodes
        .iter()
        .find(|node| node.message.id == sent.id)
        .ok_or(CHANGED)?;
    if !same_sent(&sent, &origin.message) || !eligible(store, &origin.message) {
        return Err(CHANGED);
    }
    let roles = store
        .mailboxes()
        .into_iter()
        .filter(|folder| folder.account == sent.account)
        .map(|folder| (folder.id, folder.role))
        .collect();
    let mut review = analyze(&sent, nodes, &roles, &own);
    review.sender = sender;
    Ok(Rc::new(review))
}

fn analyze(
    sent: &MessageSummary,
    nodes: Vec<ThreadNode>,
    roles: &HashMap<MailboxId, MailboxRole>,
    own: &HashSet<String>,
) -> Review {
    let mut people = Vec::new();
    let mut skipped = 0;
    let mut positions = HashMap::new();
    // The summary deliberately omits Bcc. Never inspect raw headers here.
    for (carbon, list) in [(false, &sent.to), (true, &sent.cc)] {
        for recipient in list {
            let Some(key) = key(&recipient.address) else {
                skipped += 1;
                continue;
            };
            if own.contains(&key) || positions.contains_key(&key) {
                continue;
            }
            positions.insert(key, people.len());
            people.push(Person {
                address: recipient.address.trim().to_owned(),
                carbon,
                mail: None,
            });
        }
    }

    // Query::Thread returns depth-first order, parent before children.
    // A later message on a sibling branch needs a human check. It must
    // not turn a different request into an apparent answer.
    let mut branch = HashSet::from([sent.id]);
    for node in nodes {
        let mail = node.message;
        if mail.account != sent.account || mail.thread != sent.thread || mail.id == sent.id {
            continue;
        }
        let linked = node.parent.is_some_and(|parent| branch.contains(&parent));
        if linked {
            branch.insert(mail.id);
        }
        if mail.date < sent.date
            || mail.flags.draft
            || mail.phishing()
            || mail.junk_state() == JunkState::Junk
            || !matches!(
                roles.get(&mail.mailbox),
                Some(
                    MailboxRole::Inbox
                        | MailboxRole::Archive
                        | MailboxRole::Other
                        | MailboxRole::All
                        | MailboxRole::Important
                        | MailboxRole::Flagged
                        | MailboxRole::Snoozed
                )
            )
        {
            continue;
        }
        let Some(position) = mail
            .from
            .as_ref()
            .and_then(|person| key(&person.address))
            .and_then(|key| positions.get(&key))
        else {
            continue;
        };
        let Some(person) = people.get_mut(*position) else {
            continue;
        };
        // Prefer the last linked message even if a different conversation
        // with this person later merged into the thread.
        if person
            .mail
            .is_none_or(|old| (linked, mail.date, mail.id) > (old.linked, old.date, old.id))
        {
            person.mail = Some(Arrival {
                id: mail.id,
                mailbox: mail.mailbox,
                date: mail.date,
                linked,
            });
        }
    }
    Review {
        people,
        skipped,
        sender: None,
    }
}
