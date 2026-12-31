//! Explicitly requested replies are narrower than an ordinary thread
//! reminder. Use only local, unambiguous direct replies. Never fetch a
//! message or interpret a read receipt as a response.
use crate::engine::outgoing::validate_address;
use crate::{Error, Storage, parse};
use fluxmail_proto::{
    JunkState, MailboxRole, MessageId, MessageSummary, ReplyAudience, ReplyEvidence,
    ReplyRecipient, ReplyReminder,
};
use std::collections::{HashMap, HashSet};

fn key(address: &str) -> Option<String> {
    let address = address.trim();
    validate_address(address).ok()?;
    let (local, domain) = address.rsplit_once('@')?;
    Some(format!(
        "{}@{}",
        local.to_lowercase(),
        idna::domain_to_ascii_strict(domain).ok()?
    ))
}

pub(in crate::engine) fn valid_required(required: &[String]) -> bool {
    let mut seen = HashSet::new();
    required.len() <= ReplyAudience::LIMIT
        && required.iter().all(|value| {
            value == value.trim() && key(value).is_some_and(|address| seen.insert(address))
        })
}

pub(in crate::engine) fn visible(data: &ReplyAudience, required: &[String]) -> bool {
    required.iter().all(|address| {
        data.recipients
            .iter()
            .any(|person| &person.address == address)
    })
}

/// Retain the destination's spelling of each canonical address. A partial
/// match would change which replies are needed, so require the whole set.
pub(in crate::engine) fn restored_recipients(
    data: &ReplyAudience,
    required: &[String],
) -> Option<Vec<String>> {
    let local: HashMap<_, _> = data
        .recipients
        .iter()
        .filter_map(|person| Some((key(&person.address)?, &person.address)))
        .collect();
    required
        .iter()
        .map(|person| local.get(&key(person)?).copied().cloned())
        .collect()
}

pub(in crate::engine) fn confirmed(data: &ReplyAudience, required: &[String]) -> bool {
    !required.is_empty()
        && required.iter().all(|address| {
            key(address).is_some_and(|wanted| {
                data.recipients.iter().any(|person| {
                    matches!(person.evidence, ReplyEvidence::Answered(_))
                        && key(&person.address).as_ref() == Some(&wanted)
                })
            })
        })
}

fn direct(raw: &[u8], expected_from: &str, original: &str) -> bool {
    let Some(head) = parse::arrival::read(raw) else {
        return false;
    };
    let senders = parse::from_addresses(raw);
    if head.unattended
        || matches!(head.return_path, parse::arrival::ReturnPath::Null)
        || head.values("From").count() != 1
        || senders.len() != 1
        || senders.first().and_then(|who| key(who)).as_deref() != Some(expected_from)
        || head
            .values("Auto-Submitted")
            .any(|value| !value.trim().eq_ignore_ascii_case("no"))
        || [
            "X-Autoreply",
            "X-Autorespond",
            "X-Auto-Response",
            "X-Loop",
            "Resent-From",
        ]
        .iter()
        .any(|name| head.values(name).next().is_some())
        || head
            .values("Content-Type")
            .any(|value| value.to_ascii_lowercase().contains("multipart/report"))
    {
        return false;
    }
    // A References chain containing the original earlier in the chain
    // may be an answer to someone else's message.
    match head.in_reply_to.as_slice() {
        [parent] => parent == original && head.references.last().is_none_or(|id| id == original),
        [] => head.references.last().is_some_and(|id| id == original),
        _ => false,
    }
}

fn candidate(sent: &MessageSummary, mail: &MessageSummary) -> bool {
    mail.account == sent.account
        && mail.id != sent.id
        && mail.thread == sent.thread
        && mail.date >= sent.date
        && !mail.flags.draft
        && !mail.phishing()
        && mail.junk_state() != JunkState::Junk
}

pub(in crate::engine) fn audience(
    storage: &dyn Storage,
    message: MessageId,
) -> Result<ReplyAudience, Error> {
    let sent = storage
        .summaries(&[message])?
        .into_iter()
        .next()
        .ok_or(Error::MessageNotFound(message))?;
    let mut data = with_evidence(storage, &sent, None)?;
    data.reminder = storage
        .reply_reminders()?
        .into_iter()
        .find(|r| r.message == message);
    data.required = storage.required_replies(message)?;
    Ok(data)
}

fn regular_folder(role: MailboxRole) -> bool {
    matches!(
        role,
        MailboxRole::Inbox
            | MailboxRole::Archive
            | MailboxRole::All
            | MailboxRole::Other
            | MailboxRole::Snoozed
            | MailboxRole::Important
            | MailboxRole::Flagged
    )
}

pub(in crate::engine) fn with_evidence(
    storage: &dyn Storage,
    sent: &MessageSummary,
    evidence: Option<&mut Vec<fluxmail_proto::ReviewMail>>,
) -> Result<ReplyAudience, Error> {
    inspect(storage, sent, None, evidence)
}

/// A named reminder was already checked in Sent. It stays bound to the
/// original local row even if the user files that message elsewhere.
pub(super) fn for_reminder(
    storage: &dyn Storage,
    sent: &MessageSummary,
    reminder: &ReplyReminder,
) -> Result<ReplyAudience, Error> {
    inspect(storage, sent, Some(reminder), None)
}

fn inspect(
    storage: &dyn Storage,
    sent: &MessageSummary,
    reminder: Option<&ReplyReminder>,
    mut evidence: Option<&mut Vec<fluxmail_proto::ReviewMail>>,
) -> Result<ReplyAudience, Error> {
    use sha2::{Digest, Sha256};
    let mut data = ReplyAudience {
        message: sent.id,
        account: sent.account,
        reminder: None,
        required: vec![],
        recipients: vec![],
    };
    if sent.flags.draft
        || sent.phishing()
        || sent.junk_state() == JunkState::Junk
        || reminder.is_some_and(|r| r.message != sent.id || r.account != sent.account)
        || !storage.mailbox(sent.mailbox)?.is_some_and(|b| {
            b.mailbox.account == sent.account
                && (b.mailbox.role == MailboxRole::Sent
                    || (reminder.is_some() && regular_folder(b.mailbox.role)))
        })
    {
        return Ok(data);
    }
    let mut own: HashSet<_> = storage
        .identities(None)?
        .iter()
        .filter_map(|id| key(id.address.as_str()))
        .chain(
            storage
                .accounts()?
                .iter()
                .filter_map(|a| key(a.address.as_str())),
        )
        .collect();
    own.extend(sent.from.as_ref().and_then(|sender| key(&sender.address)));
    let mut positions = HashMap::new();
    for who in &sent.to {
        let Some(address) = key(&who.address) else {
            continue;
        };
        if own.contains(&address) || positions.contains_key(&address) {
            continue;
        }
        positions.insert(address, data.recipients.len());
        data.recipients.push(ReplyRecipient {
            address: who.address.trim().to_owned(),
            evidence: ReplyEvidence::Waiting,
        });
    }
    let mut thread = storage.thread(sent.thread)?;
    let mut original = storage
        .message_links(sent.id)?
        .and_then(|links| links.message_id)
        .filter(|id| !id.is_empty());
    if let Some(id) = original.as_deref() {
        // A store may expose the Sent message again under All Mail or a
        // project label. Only server-backed copies can share its identity.
        let labels: HashSet<_> = storage
            .message_copies(sent.id)?
            .into_iter()
            .filter(|copy| copy.date == sent.date && copy.from == sent.from && copy.to == sent.to)
            .map(|copy| copy.id)
            .collect();
        for mail in &thread {
            if !labels.contains(&mail.id)
                && mail.account == sent.account
                && storage
                    .message_links(mail.id)?
                    .and_then(|links| links.message_id)
                    .as_deref()
                    == Some(id)
            {
                original = None;
                break;
            }
        }
    }
    thread.sort_by_key(|mail| (mail.date, mail.id));
    for mail in thread.iter().filter(|mail| candidate(sent, mail)) {
        let Some(from) = mail.from.as_ref().and_then(|sender| key(&sender.address)) else {
            continue;
        };
        let Some(person) = positions
            .get(&from)
            .and_then(|&index| data.recipients.get_mut(index))
        else {
            continue;
        };
        if !storage
            .mailbox(mail.mailbox)?
            .is_some_and(|b| regular_folder(b.mailbox.role))
        {
            continue;
        }
        if let Some(id) = &original
            && let Some(raw) = storage.message_body(mail.id)?
            && direct(&raw, &from, id)
        {
            person.evidence = ReplyEvidence::Answered(mail.id);
            if let Some(items) = evidence.as_deref_mut()
                && let Some(rfc_id) = storage
                    .message_links(mail.id)?
                    .and_then(|links| links.message_id)
                && !rfc_id.is_empty()
                && rfc_id.len() <= 998
                && !rfc_id.chars().any(char::is_control)
            {
                items.push(fluxmail_proto::ReviewMail {
                    message: mail.id,
                    mailbox: mail.mailbox,
                    sender: person.address.clone(),
                    subject: mail.subject.clone(),
                    key: fluxmail_proto::ReviewKey {
                        rfc_id,
                        date: mail.date,
                        digest: Sha256::digest(&raw).into(),
                    },
                });
            }
        } else if !matches!(person.evidence, ReplyEvidence::Answered(_)) {
            person.evidence = ReplyEvidence::Check(mail.id);
        }
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restoring_required_people_uses_the_local_spelling_and_never_a_partial_set() {
        let local = ReplyAudience {
            message: MessageId::new(1),
            account: fluxmail_proto::AccountId::new(1),
            reminder: None,
            required: Vec::new(),
            recipients: vec![ReplyRecipient {
                address: "Lee@例子.公司".into(),
                evidence: ReplyEvidence::Waiting,
            }],
        };
        let mut group = vec!["LEE@xn--fsqu00a.xn--55qx5d".to_owned()];
        assert_eq!(
            restored_recipients(&local, &group).unwrap(),
            ["Lee@例子.公司"]
        );
        group.push("unavailable@example.org".into());
        assert!(restored_recipients(&local, &group).is_none());
    }

    #[test]
    fn a_direct_answer_needs_one_sender_the_original_and_no_automatic_or_ambiguous_headers() {
        let check = |headers: &str| {
            let mail = format!(
                "From: Ada <ada@example.org>\r\nSubject: Quote\r\n{headers}\r\n\r\nReceived."
            );
            direct(mail.as_bytes(), "ada@example.org", "sent@example.org")
        };
        let direct = "In-Reply-To: <sent@example.org>";
        assert!(check(direct));
        assert!(check("References: <old@example.org> <sent@example.org>"));
        for bad in [
            "Auto-Submitted: auto-replied",
            "X-Autoreply: yes",
            "From: sender@example.org",
            "Precedence: bulk",
            "Content-Type: multipart/report",
            "References: <sent@example.org> <sibling@example.org>",
            "In-Reply-To: <another@example.org>",
        ] {
            assert!(!check(&format!("{direct}\r\n{bad}")), "{bad}");
        }
        assert!(!check("In-Reply-To: <other@example.org>"));
        assert!(!valid_required(&[
            "ADA@example.org".into(),
            "ada@example.org".into()
        ]));
    }
}
