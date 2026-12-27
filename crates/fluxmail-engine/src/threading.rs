//! Conversations as trees: which message answers which, and the subject
//! fallback that files reference-less replies.
//!
//! Membership of a conversation is storage's business (message ids,
//! `References`, the server's thread id, and the subject rule below). This
//! module builds the reply tree of a conversation's messages the way Jamie
//! Zawinski's threading algorithm does: one container per Message-ID that
//! any message names, linked along each `References` chain, so a message
//! whose parent was never stored still hangs from the right place.

use std::collections::HashMap;

use fluxmail_proto::{MessageId, MessageSummary, ThreadNode};

use crate::ThreadLinks;

/// How far apart, in seconds, two messages without `References` may be to
/// be filed together by their subject: a reply that lost its headers
/// belongs to a conversation of the last month, not to any message of the
/// same title from years ago.
pub const SUBJECT_WINDOW: i64 = 30 * 24 * 60 * 60;

/// What the subject fallback compares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectKey {
    /// The subject without reply and forward markers, list tags and
    /// surrounding space, in lowercase, with runs of white space folded.
    pub base: String,
    /// The subject had a reply or forward marker (`Re:`, `Fwd:`, `AW:`,
    /// `回复:`...).
    pub reply: bool,
}

/// The key of a message for the subject fallback; `None` for a message
/// that names others by `In-Reply-To` or `References` (those thread by
/// them) and for one with nothing left of its subject.
#[must_use]
pub fn subject_key(subject: &str, links: &ThreadLinks) -> Option<SubjectKey> {
    if !links.in_reply_to.is_empty() || !links.references.is_empty() {
        return None;
    }
    let (base, reply) = base_subject(subject);
    (!base.is_empty()).then_some(SubjectKey { base, reply })
}

/// Reply and forward markers, in lowercase: a marker is one of these, an
/// optional counter (`[2]`, `(2)`) and a colon.
const MARKERS: [&str; 14] = [
    "re", "fw", "fwd", "aw", "wg", "sv", "vs", "antw", "tr", "rv", "enc", "res", "rif", "odp",
];

/// Markers of the CJK mail clients, written with a colon of either width.
const CJK_MARKERS: [&str; 7] = ["回复", "答复", "回覆", "转发", "轉發", "转寄", "轉寄"];

/// Trailing forward marks (`(fwd)`), in lowercase.
const TRAILERS: [&str; 4] = ["(fwd)", "(fw)", "（转发）", "（轉發）"];

/// The base subject (RFC 5256 section 2.1): the subject without leading
/// reply and forward markers, leading `[list]` tags, and a trailing
/// `(fwd)`, in lowercase with white space folded; and whether a marker was
/// there.
#[must_use]
pub fn base_subject(subject: &str) -> (String, bool) {
    let mut rest = subject.trim();
    let mut reply = false;
    loop {
        if let Some(before) = strip_trailer(rest) {
            rest = before.trim_end();
            reply = true;
            continue;
        }
        if let Some(after) = rest.strip_prefix('[')
            && let Some((_, after)) = after.split_once(']')
            && !after.trim().is_empty()
        {
            rest = after.trim_start();
            continue;
        }
        if let Some(after) = strip_marker(rest) {
            rest = after.trim_start();
            reply = true;
            continue;
        }
        break;
    }
    let mut base = String::with_capacity(rest.len());
    for word in rest.split_whitespace() {
        if !base.is_empty() {
            base.push(' ');
        }
        base.extend(word.chars().flat_map(char::to_lowercase));
    }
    (base, reply)
}

/// Markers that mean a forward; the other [`MARKERS`] mean a reply.
const FORWARD_MARKERS: [&str; 7] = ["fw", "fwd", "wg", "vs", "tr", "rv", "enc"];

/// Forward markers of the CJK mail clients.
const CJK_FORWARD_MARKERS: [&str; 4] = ["转发", "轉發", "转寄", "轉寄"];

/// Whether `subject` starts with a marker that says it is a forward
/// (`forward`) or an answer (not `forward`), as `Fwd:` or `Re:` do: the
/// subject of an answer or a forward gets such a marker once, not once per
/// round trip.
#[must_use]
pub fn starts_with_marker(subject: &str, forward: bool) -> bool {
    let rest = subject.trim_start();
    let Some(after) = strip_marker(rest) else {
        return false;
    };
    let head = rest
        .get(..rest.len().saturating_sub(after.len()))
        .unwrap_or(rest);
    let token: String = head
        .chars()
        .take_while(|ch| ch.is_alphabetic())
        .flat_map(char::to_lowercase)
        .collect();
    let says_forward =
        FORWARD_MARKERS.contains(&token.as_str()) || CJK_FORWARD_MARKERS.contains(&token.as_str());
    says_forward == forward
}

/// `text` without its trailing forward mark, if it ends with one. Only the
/// end is read: a subject may have as many marks as it has room for.
fn strip_trailer(text: &str) -> Option<&str> {
    TRAILERS.iter().find_map(|trailer| {
        let (before, end) = text.split_at_checked(text.len().checked_sub(trailer.len())?)?;
        end.eq_ignore_ascii_case(trailer).then_some(before)
    })
}

/// `text` without its leading marker, if it starts with one.
fn strip_marker(text: &str) -> Option<&str> {
    // `fw` is a prefix of `fwd`: the marker that fits a whole colon decides.
    MARKERS
        .iter()
        .filter_map(|marker| {
            let head = text.get(..marker.len())?;
            head.eq_ignore_ascii_case(marker)
                .then(|| text.get(marker.len()..))
                .flatten()
        })
        .chain(
            CJK_MARKERS
                .iter()
                .filter_map(|marker| text.strip_prefix(marker)),
        )
        .find_map(after_colon)
}

/// What follows the colon of a marker (after an optional counter,
/// `Re[2]:` or `Re(2):`) in `after_token`, the text after the marker's
/// letters; `None` when no colon follows.
fn after_colon(after_token: &str) -> Option<&str> {
    let mut rest = after_token.trim_start();
    for (open, close) in [('[', ']'), ('(', ')')] {
        if let Some(inside) = rest.strip_prefix(open)
            && let Some((counter, after)) = inside.split_once(close)
            && !counter.is_empty()
            && counter.chars().all(|ch| ch.is_ascii_digit())
        {
            rest = after.trim_start();
            break;
        }
    }
    rest.strip_prefix(':').or_else(|| rest.strip_prefix('：'))
}

/// How many of the ids a message names, counted from its parent back, shape
/// the tree. A header has room for tens of thousands, and linking a chain of
/// them takes quadratic time.
const MAX_NAMED: usize = 256;

/// How many ids named by messages but belonging to none hold a place in the
/// tree. Past it they join nothing: linking walks up the tree, so places
/// without end would take quadratic time however few each message named.
const MAX_GAPS: usize = 1_024;

/// The reply tree of a conversation's messages, depth first: each message
/// after the one it answers, siblings and branches oldest first.
///
/// A message's parent is the last id of its `References` (its first
/// `In-Reply-To` id when it has no `References`). A parent that is not
/// among `members` stays a gap: the message hangs from its nearest ancestor
/// that is, or starts a branch. A branch that starts with a reply that
/// names no one (no `References`, no `In-Reply-To`, a reply marker in its
/// subject) hangs from the latest earlier message of the same base subject
/// within [`SUBJECT_WINDOW`] that names no one either.
#[must_use]
pub fn tree(members: Vec<(MessageSummary, ThreadLinks)>) -> Vec<ThreadNode> {
    // The parent of each node of the tree: first a node for every member, in
    // their order, then one for each id named that is none of them.
    let mut above: Vec<Option<usize>> = vec![None; members.len()];
    let mut by_id: HashMap<&str, usize> = HashMap::with_capacity(members.len());
    for (index, (_, links)) in members.iter().enumerate() {
        // A copy of a message (in another folder) keeps a node no id names.
        if let Some(id) = links.message_id.as_deref() {
            by_id.entry(id).or_insert(index);
        }
    }

    for (index, (_, links)) in members.iter().enumerate() {
        let named: &[String] = if links.references.is_empty() {
            links.in_reply_to.get(..1).unwrap_or_default()
        } else {
            &links.references
        };
        let mut previous: Option<usize> = None;
        for id in named.iter().skip(named.len().saturating_sub(MAX_NAMED)) {
            let current = match by_id.get(id.as_str()) {
                Some(&held) => held,
                None if above.len() - members.len() < MAX_GAPS => {
                    let created = above.len();
                    above.push(None);
                    by_id.insert(id.as_str(), created);
                    created
                }
                None => continue,
            };
            if let Some(before) = previous
                && above.get(current) == Some(&None)
                && !is_ancestor(&above, current, before)
                && let Some(slot) = above.get_mut(current)
            {
                *slot = Some(before);
            }
            previous = Some(current);
        }
        // The message is definitely the child of the last id: that settles
        // whatever its earlier mentions presumed.
        if let Some(parent) = previous
            && parent != index
            && !is_ancestor(&above, index, parent)
            && let Some(slot) = above.get_mut(index)
        {
            *slot = Some(parent);
        }
    }

    // Each message's nearest ancestor that is a message of the conversation.
    let up = |at: usize| above.get(at).copied().flatten();
    let mut parents: Vec<Option<usize>> = (0..members.len())
        .map(|index| std::iter::successors(up(index), |&at| up(at)).find(|&at| at < members.len()))
        .collect();

    attach_by_subject(&members, &mut parents);

    let key = |index: usize| {
        members
            .get(index)
            .map_or((i64::MIN, MessageId::new(0)), |(summary, _)| {
                (summary.date, summary.id)
            })
    };
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); members.len()];
    let mut roots: Vec<usize> = Vec::new();
    for (index, parent) in parents.iter().enumerate() {
        match parent.and_then(|parent| children.get_mut(parent)) {
            Some(siblings) => siblings.push(index),
            None => roots.push(index),
        }
    }
    roots.sort_by_key(|index| key(*index));
    for siblings in &mut children {
        siblings.sort_by_key(|index| key(*index));
    }

    let mut order: Vec<(usize, u32)> = Vec::with_capacity(members.len());
    let mut stack: Vec<(usize, u32)> = roots.into_iter().rev().map(|root| (root, 0)).collect();
    while let Some((index, depth)) = stack.pop() {
        order.push((index, depth));
        if let Some(below) = children.get(index) {
            stack.extend(below.iter().rev().map(|child| (*child, depth + 1)));
        }
    }

    let ids: Vec<MessageId> = members.iter().map(|(summary, _)| summary.id).collect();
    let mut slots: Vec<Option<MessageSummary>> = members
        .into_iter()
        .map(|(summary, _)| Some(summary))
        .collect();
    order
        .into_iter()
        .filter_map(|(index, depth)| {
            let message = slots.get_mut(index)?.take()?;
            let parent = parents
                .get(index)
                .copied()
                .flatten()
                .and_then(|parent| ids.get(parent).copied());
            Some(ThreadNode {
                message,
                parent,
                depth,
            })
        })
        .collect()
}

/// Whether `ancestor` is `of` or above it in the tree.
fn is_ancestor(above: &[Option<usize>], ancestor: usize, of: usize) -> bool {
    let mut at = Some(of);
    let mut steps = above.len();
    while let Some(current) = at {
        if current == ancestor {
            return true;
        }
        if steps == 0 {
            return true;
        }
        steps -= 1;
        at = above.get(current).copied().flatten();
    }
    false
}

/// Hangs each branch that starts with a reply naming no one from the latest
/// earlier branch start of the same base subject that names no one either.
fn attach_by_subject(members: &[(MessageSummary, ThreadLinks)], parents: &mut [Option<usize>]) {
    let keys: Vec<Option<SubjectKey>> = members
        .iter()
        .map(|(summary, links)| subject_key(&summary.subject, links))
        .collect();
    let when = |index: usize| {
        members
            .get(index)
            .map(|(summary, _)| (summary.date, summary.id))
    };
    let mut starts: Vec<usize> = parents
        .iter()
        .enumerate()
        .filter(|(index, parent)| parent.is_none() && keys.get(*index).is_some_and(Option::is_some))
        .map(|(index, _)| index)
        .collect();
    starts.sort_by_key(|index| when(*index));
    let mut earlier: HashMap<&str, Vec<usize>> = HashMap::new();
    for index in starts {
        let Some(Some(key)) = keys.get(index) else {
            continue;
        };
        let Some((date, _)) = when(index) else {
            continue;
        };
        let candidates = earlier.entry(key.base.as_str()).or_default();
        if key.reply
            && let Some(&target) = candidates.iter().rev().find(|candidate| {
                when(**candidate)
                    .is_some_and(|(held, _)| date.saturating_sub(held) <= SUBJECT_WINDOW)
            })
            && let Some(slot) = parents.get_mut(index)
        {
            *slot = Some(target);
        }
        candidates.push(index);
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{AccountId, MailboxId, MessageFlags, ThreadId};

    use super::*;

    fn member(
        id: i64,
        date: i64,
        subject: &str,
        message_id: &str,
        references: &[&str],
    ) -> (MessageSummary, ThreadLinks) {
        (
            MessageSummary {
                id: MessageId::new(id),
                account: AccountId::new(1),
                mailbox: MailboxId::new(1),
                thread: ThreadId::new(1),
                subject: subject.to_owned(),
                from: None,
                to: Vec::new(),
                cc: Vec::new(),
                date,
                flags: MessageFlags::default(),
                keywords: Vec::new(),
                tags: Vec::new(),
                size: 0,
                has_attachments: Some(false),
                preview: None,
                snoozed_until: None,
                returned_at: None,
                pinned: false,
                set_aside: false,
                muted: false,
                screening: fluxmail_proto::Screening::Clear,
                focused: None,
                priority: None,
                sensitivity: None,
                list_id: None,
                unsubscribe_hint: None,
                follow_up: None,
            },
            ThreadLinks {
                message_id: (!message_id.is_empty()).then(|| message_id.to_owned()),
                references: references.iter().map(|id| (*id).to_owned()).collect(),
                ..ThreadLinks::default()
            },
        )
    }

    /// `(id, parent, depth)` of each node in order.
    fn shape(nodes: &[ThreadNode]) -> Vec<(i64, Option<i64>, u32)> {
        nodes
            .iter()
            .map(|node| {
                (
                    node.message.id.get(),
                    node.parent.map(MessageId::get),
                    node.depth,
                )
            })
            .collect()
    }

    #[test]
    fn base_subjects_lose_markers_tags_and_case() {
        for (subject, base, reply) in [
            ("Lunch", "lunch", false),
            ("  Re: Lunch ", "lunch", true),
            ("RE: Re[2]: FW: Lunch", "lunch", true),
            ("AW: SV: Lunch", "lunch", true),
            ("Fwd: Re: Fwd: Lunch", "lunch", true),
            ("回复：转发: Lunch", "lunch", true),
            ("答复:  Lunch   plans", "lunch plans", true),
            ("Lunch (fwd)", "lunch", true),
            ("Lunch (FW) (Fwd)", "lunch", true),
            ("午餐（转发）", "午餐", true),
            ("[dev] Re: [dev] Lunch", "lunch", true),
            ("[PATCH 1/2] Lunch", "lunch", false),
            ("[only a tag]", "[only a tag]", false),
            ("Re:", "", true),
            ("Reply to all", "reply to all", false),
            ("Reference: 12", "reference: 12", false),
        ] {
            assert_eq!(base_subject(subject), (base.to_owned(), reply), "{subject}");
        }
    }

    /// The in-memory storage follows the subject rule as SQLite does (the
    /// same cases are in its storage tests).
    #[test]
    fn the_subject_rule_does_not_depend_on_the_order_of_arrival() {
        use crate::testing::MemoryStorage;
        use crate::{NewMessage, Storage as _};
        use fluxmail_proto::{EmailAddress, MailboxRole, NewAccount};

        const DAY: i64 = 24 * 60 * 60;
        let threads = |days: &[i64], batched: bool| -> Vec<i64> {
            let mut storage = MemoryStorage::default();
            let account = storage
                .insert_account(&NewAccount {
                    display_name: String::new(),
                    address: EmailAddress::parse("ada@example.com").unwrap(),
                })
                .unwrap()
                .id;
            let inbox = storage.seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
            let messages: Vec<NewMessage> = (1..)
                .zip(days)
                .map(|(uid, day)| NewMessage {
                    uid,
                    subject: if *day == 8 { "Re: Weekly" } else { "Weekly" }.to_owned(),
                    date: day * DAY,
                    ..NewMessage::default()
                })
                .collect();
            let batches = if batched {
                vec![messages]
            } else {
                messages.into_iter().map(|message| vec![message]).collect()
            };
            let mut ids = Vec::new();
            for batch in batches {
                let added = storage.insert_messages(inbox, batch).unwrap().added;
                ids.extend(added.iter().map(|summary| summary.id));
            }
            // The day of the plain message each reply is filed with.
            let mut stored = storage.summaries(&ids).unwrap();
            stored.sort_by_key(|summary| summary.date);
            let reply = stored.pop().unwrap();
            assert_ne!(stored[0].thread, stored[1].thread, "{days:?}");
            stored
                .iter()
                .filter(|plain| plain.thread == reply.thread)
                .map(|plain| plain.date / DAY)
                .collect()
        };
        for days in [[0, 7, 8], [8, 7, 0], [7, 8, 0], [8, 0, 7], [0, 8, 7]] {
            assert_eq!(threads(&days, true), [7], "{days:?}");
        }
        for days in [[0, 7, 8], [8, 7, 0], [7, 8, 0]] {
            assert_eq!(threads(&days, false), [7], "{days:?}");
        }
        // The reply was filed before the nearer message came.
        for days in [[8, 0, 7], [0, 8, 7]] {
            assert_eq!(threads(&days, false), [0], "{days:?}");
        }
    }

    /// Quadratic scanning would take hours: the test runner's time limit
    /// fails it.
    #[test]
    fn a_huge_subject_takes_linear_time() {
        for (subject, reply) in [
            (format!("{}Lunch", "[a]".repeat(350_000)), false),
            (format!("{}Lunch", "Re: ".repeat(250_000)), true),
            (format!("Lunch{}", " (fwd)".repeat(170_000)), true),
        ] {
            assert_eq!(base_subject(&subject), ("lunch".to_owned(), reply));
        }
    }

    #[test]
    fn only_messages_that_name_no_one_have_a_subject_key() {
        let mut links = ThreadLinks::default();
        assert_eq!(
            subject_key("Re: Lunch", &links),
            Some(SubjectKey {
                base: "lunch".to_owned(),
                reply: true
            })
        );
        assert_eq!(subject_key("Re:", &links), None);
        links.references = vec!["a@x".to_owned()];
        assert_eq!(subject_key("Re: Lunch", &links), None);
    }

    #[test]
    fn a_chain_of_replies_nests() {
        let nodes = tree(vec![
            member(3, 30, "Re: Re: Lunch", "c@x", &["a@x", "b@x"]),
            member(1, 10, "Lunch", "a@x", &[]),
            member(2, 20, "Re: Lunch", "b@x", &["a@x"]),
        ]);
        assert_eq!(
            shape(&nodes),
            vec![(1, None, 0), (2, Some(1), 1), (3, Some(2), 2)]
        );
    }

    #[test]
    fn a_missing_parent_leaves_a_gap_the_message_hangs_over() {
        // `b` was never stored: `c` hangs from `a`, one level down, and
        // `d`, which answers only the missing `x`, starts a branch.
        let nodes = tree(vec![
            member(1, 10, "Lunch", "a@x", &[]),
            member(3, 30, "Re: Lunch", "c@x", &["a@x", "b@x"]),
            member(4, 40, "Re: Dinner", "d@x", &["x@x"]),
        ]);
        assert_eq!(
            shape(&nodes),
            vec![(1, None, 0), (3, Some(1), 1), (4, None, 0)]
        );
    }

    #[test]
    fn siblings_are_oldest_first_and_branches_follow_their_parent() {
        let nodes = tree(vec![
            member(5, 50, "Re: Lunch", "e@x", &["a@x"]),
            member(1, 10, "Lunch", "a@x", &[]),
            member(2, 20, "Re: Lunch", "b@x", &["a@x"]),
            member(4, 40, "Re: Lunch", "d@x", &["a@x", "b@x"]),
        ]);
        assert_eq!(
            shape(&nodes),
            vec![
                (1, None, 0),
                (2, Some(1), 1),
                (4, Some(2), 2),
                (5, Some(1), 1)
            ]
        );
    }

    #[test]
    fn references_that_form_a_loop_do_not_hang_the_tree() {
        let nodes = tree(vec![
            member(1, 10, "A", "a@x", &["b@x"]),
            member(2, 20, "B", "b@x", &["a@x"]),
        ]);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes.iter().filter(|node| node.depth == 0).count(), 1);
    }

    /// Quadratic walking would take minutes: the test runner's time limit
    /// fails it.
    #[test]
    fn a_huge_references_header_takes_linear_time() {
        let ids: Vec<String> = (0..300_000).map(|n| format!("{n}@x")).collect();
        let named: Vec<&str> = ids.iter().map(String::as_str).collect();
        let nodes = tree(vec![
            member(1, 10, "Lunch", "299999@x", &[]),
            member(2, 20, "Re: Lunch", "reply@x", &named),
        ]);
        assert_eq!(shape(&nodes), vec![(1, None, 0), (2, Some(1), 1)]);
    }

    #[test]
    fn only_so_many_missing_messages_hold_a_place() {
        let ids: Vec<String> = (0..MAX_GAPS).map(|n| format!("{n}@x")).collect();
        let mut members: Vec<_> = ids
            .chunks(MAX_NAMED)
            .zip(100..)
            .map(|(named, id)| {
                let named: Vec<&str> = named.iter().map(String::as_str).collect();
                member(id, id, "Fill", &format!("{id}@fill"), &named)
            })
            .collect();
        members.extend([
            member(1, 1, "Re: Late", "reply@x", &["late@x"]),
            member(2, 2, "Late", "late@x", &[]),
            member(3, 3, "A", "a@x", &[]),
            member(4, 4, "B", "b@x", &["a@x", "gap@x"]),
            member(5, 5, "C", "c@x", &["gap@x"]),
        ]);
        let nodes = tree(members);
        let parent = |id| {
            let node = nodes
                .iter()
                .find(|node| node.message.id == MessageId::new(id));
            node.unwrap().parent
        };
        // Messages of the conversation are no gaps, however late they come.
        assert_eq!(parent(1), Some(MessageId::new(2)));
        assert_eq!(parent(4), Some(MessageId::new(3)));
        // `gap@x` holds no place, so nothing joins the two that name it.
        assert_eq!(parent(5), None);
    }

    #[test]
    fn a_reply_without_references_hangs_from_the_earlier_message_of_its_subject() {
        let day = 24 * 60 * 60;
        let nodes = tree(vec![
            member(1, 10 * day, "Lunch", "a@x", &[]),
            member(2, 12 * day, "RE: lunch", "b@x", &[]),
            // Another reply, later: it hangs from the latest before it.
            member(3, 13 * day, "Re: Lunch", "c@x", &[]),
            // Too late for the window: a branch of its own.
            member(4, 100 * day, "Re: Lunch", "d@x", &[]),
            // Two plain mails of one title are two conversations' starts.
            member(5, 14 * day, "Lunch", "e@x", &[]),
        ]);
        assert_eq!(
            shape(&nodes),
            vec![
                (1, None, 0),
                (2, Some(1), 1),
                (3, Some(2), 2),
                (5, None, 0),
                (4, None, 0)
            ]
        );
    }

    #[test]
    fn a_reply_that_names_a_parent_does_not_take_the_subject_fallback() {
        let nodes = tree(vec![
            member(1, 10, "Lunch", "a@x", &[]),
            member(2, 20, "Re: Lunch", "b@x", &["gone@x"]),
        ]);
        assert_eq!(shape(&nodes), vec![(1, None, 0), (2, None, 0)]);
    }
}
