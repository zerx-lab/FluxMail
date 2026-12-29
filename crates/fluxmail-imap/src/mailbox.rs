//! Mailbox commands and their answers as the engine sees them: `LIST` (with
//! `STATUS` inside when the server can), `LSUB`, `STATUS`, `SELECT` and
//! `SELECT` with QRESYNC.

use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;

use fluxmail_engine::{
    FlagState, MailboxStatus, QresyncState, RemoteError, RemoteMailbox, SelectedMailbox,
    SessionFeatures, Uid,
};
use fluxmail_proto::MailboxRole;

use crate::client::Answer;
use crate::command::Command;
use crate::error::protocol;
use crate::message;
use crate::response::{self, Code, ListEntry, Response, StatusData};
use crate::utf7;

/// What `STATUS` is asked for: enough to tell whether a mailbox changed, and
/// with STATUS=SIZE (RFC 8438) how much it holds.
pub(crate) fn status_items(features: SessionFeatures) -> String {
    let mut items = String::from("(MESSAGES UIDNEXT UIDVALIDITY UNSEEN");
    if features.condstore {
        items.push_str(" HIGHESTMODSEQ");
    }
    if features.status_size {
        items.push_str(" SIZE");
    }
    items.push(')');
    items
}

/// Every mailbox. `RETURN` options (RFC 5258, 5819, 6154) carry what the
/// server can: `SUBSCRIBED` (else the caller asks `LSUB`), `STATUS` answers
/// in the same round trip, and `SPECIAL-USE`, so roles do not depend on a
/// server volunteering them.
pub(crate) fn list_command(features: SessionFeatures) -> Command<'static> {
    let mut options: Vec<String> = Vec::new();
    if features.list_extended {
        options.push(String::from("SUBSCRIBED"));
    }
    if features.special_use && (features.list_extended || features.list_status) {
        options.push(String::from("SPECIAL-USE"));
    }
    if features.list_status {
        options.push(format!("STATUS {}", status_items(features)));
    }
    // The colors and the account's rights come with the list (RFC 9590 and
    // RFC 8440), not one command for each mailbox.
    if features.list_extended && features.list_metadata && features.metadata {
        options.push(format!(
            "METADATA ({} {})",
            crate::session::COLOR_ENTRY,
            crate::session::PLAIN_COLOR_ENTRY
        ));
    }
    if features.list_extended && features.list_myrights && features.acl {
        options.push(String::from("MYRIGHTS"));
    }
    let command = Command::new("LIST").arg("\"\"").arg("\"*\"");
    if options.is_empty() {
        command
    } else {
        command.arg(&format!("RETURN ({})", options.join(" ")))
    }
}

/// The subscribed mailboxes of servers without LIST-EXTENDED.
pub(crate) fn lsub_command() -> Command<'static> {
    Command::new("LSUB").arg("\"\"").arg("\"*\"")
}

/// The mailboxes of the answers to `LIST` and, when sent, `LSUB`, each with
/// the `STATUS` the server sent for it when there was one.
pub(crate) fn parse_list(answers: &[&Answer], utf8: bool) -> Vec<RemoteMailbox> {
    let mut entries: Vec<ListEntry> = Vec::new();
    let mut subscribed: HashSet<String> = HashSet::new();
    let mut statuses: HashMap<String, MailboxStatus> = HashMap::new();
    for answer in answers {
        for line in &answer.untagged {
            match response::parse(line) {
                Some(Response::List(entry)) if entry.lsub => {
                    subscribed.insert(key(&entry.name).to_owned());
                }
                Some(Response::List(entry)) => entries.push(entry),
                Some(Response::Status(data)) => {
                    // A server that leaves out an item we asked for gets no
                    // status: the engine asks for it again with `STATUS`.
                    if let Ok(status) = status_of(&data) {
                        statuses.insert(key(&data.mailbox).to_owned(), status);
                    }
                }
                _ => {}
            }
        }
    }
    entries
        .iter()
        .map(|entry| {
            let mut mailbox = describe(entry, utf8);
            if subscribed.contains(key(&entry.name)) {
                mailbox.subscribed = Some(true);
            }
            mailbox.status = statuses.get(key(&entry.name)).copied();
            mailbox
        })
        .collect()
}

/// The `STATUS` answer of a `STATUS` command.
pub(crate) fn parse_status(answer: &Answer) -> Result<MailboxStatus, RemoteError> {
    for line in &answer.untagged {
        if let Some(Response::Status(data)) = response::parse(line) {
            return status_of(&data)
                .map_err(|missing| protocol(format!("the server did not report {missing}")));
        }
    }
    Err(protocol("the server sent no STATUS answer"))
}

/// The statuses the answers to `STATUS` commands sent together carried, by
/// the [`key`] of the mailbox each names: they may come in any order. A
/// refused command brings none, and an answer that leaves out an item
/// FluxMail needs counts as none.
pub(crate) fn statuses(answers: &[Answer]) -> HashMap<String, MailboxStatus> {
    let mut statuses = HashMap::new();
    for line in answers.iter().flat_map(|answer| &answer.untagged) {
        if let Some(Response::Status(data)) = response::parse(line)
            && let Ok(status) = status_of(&data)
        {
            statuses.insert(key(&data.mailbox).to_owned(), status);
        }
    }
    statuses
}

/// The untagged answers to a `SELECT` that speak of the mailbox it opened.
/// What a server still had to say about the one selected before comes first
/// and ends with `* OK [CLOSED]` (RFC 7162 section 3.2.11).
pub(crate) fn of_selected(answer: &Answer) -> &[Vec<u8>] {
    const CLOSED: &[u8] = b"* OK [CLOSED]";
    let start = answer
        .untagged
        .iter()
        .rposition(|line| {
            line.get(..CLOSED.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(CLOSED))
        })
        .map_or(0, |closed| closed + 1);
    answer.untagged.get(start..).unwrap_or_default()
}

/// What a successful `SELECT` told: everything but the mailbox's flags.
/// `UIDVALIDITY` and the rest arrive as `* OK [code]` lines; some servers
/// repeat them in the tagged answer.
pub(crate) fn parse_select(answer: &Answer) -> Result<SelectedMailbox, RemoteError> {
    let mut uid_validity = None;
    let mut uid_next = None;
    let mut highest_mod_seq = None;
    let mut exists = 0;
    let mut codes: Vec<Code> = Vec::new();
    for line in of_selected(answer) {
        match response::parse(line) {
            Some(Response::State(completion)) => codes.extend(completion.code),
            Some(Response::Exists(count)) => exists = count,
            _ => {}
        }
    }
    codes.extend(answer.completion.code.clone());
    for code in codes {
        match code {
            Code::UidValidity(value) => uid_validity = Some(value),
            Code::UidNext(value) => uid_next = Some(value),
            Code::HighestModSeq(value) => highest_mod_seq = Some(value),
            _ => {}
        }
    }
    Ok(SelectedMailbox {
        uid_validity: uid_validity
            .ok_or_else(|| protocol("the server did not report UIDVALIDITY"))?,
        exists,
        uid_next,
        highest_mod_seq,
    })
}

/// `SELECT` with QRESYNC (RFC 7162 section 3.2.5): `known` says what the
/// client holds.
pub(crate) fn select_qresync_command<'a>(
    remote: &str,
    known: &QresyncState,
) -> Result<Command<'a>, RemoteError> {
    let known_uids = known
        .known_uids
        .as_ref()
        .map(|uids| format!(" {}:{}", uids.start(), uids.end()))
        .unwrap_or_default();
    Command::new("SELECT").mailbox(remote).map(|command| {
        command.arg(&format!(
            "(QRESYNC ({} {}{known_uids}))",
            known.uid_validity, known.mod_seq
        ))
    })
}

/// The uids expunged and the messages changed that a `SELECT` with QRESYNC
/// reported.
pub(crate) fn parse_resync(answer: &Answer) -> (Vec<RangeInclusive<Uid>>, Vec<FlagState>) {
    let mut vanished = Vec::new();
    let mut changed = Vec::new();
    for line in of_selected(answer) {
        match response::parse(line) {
            Some(Response::Vanished { uids, .. }) => vanished.extend(uids),
            Some(Response::Fetch(fetch)) => {
                if let (Some(uid), Some(names)) = (fetch.uid, fetch.flags.as_deref()) {
                    let (flags, keywords) = message::flags_of(names);
                    changed.push(FlagState {
                        uid,
                        flags,
                        keywords,
                        mod_seq: fetch.mod_seq,
                    });
                }
            }
            _ => {}
        }
    }
    changed.sort_unstable_by_key(|state| state.uid);
    (vanished, changed)
}

/// The status of a `STATUS` answer, or the first of the items FluxMail
/// needs that is missing.
fn status_of(data: &StatusData) -> Result<MailboxStatus, &'static str> {
    Ok(MailboxStatus {
        uid_validity: data
            .get("UIDVALIDITY")
            .and_then(|value| u32::try_from(value).ok())
            .ok_or("UIDVALIDITY")?,
        uid_next: data
            .get("UIDNEXT")
            .and_then(|value| u32::try_from(value).ok()),
        exists: data
            .get("MESSAGES")
            .and_then(|value| u32::try_from(value).ok())
            .ok_or("MESSAGES")?,
        unseen: data
            .get("UNSEEN")
            .and_then(|value| u32::try_from(value).ok())
            .ok_or("UNSEEN")?,
        // RFC 7162 section 3.1.2.2: 0 stands for a mailbox that keeps no
        // mod-sequences, which a `SELECT` reports as `NOMODSEQ`.
        highest_mod_seq: data.get("HIGHESTMODSEQ").filter(|value| *value != 0),
        size: data.get("SIZE"),
    })
}

/// The `STATUS` answer of a notification (RFC 5465): the mailbox's name as
/// the server sent it.
pub(crate) fn status_mailbox(line: &[u8]) -> Option<String> {
    match response::parse(line) {
        Some(Response::Status(data)) => Some(data.mailbox),
        _ => None,
    }
}

/// What `LIST` and `STATUS` answers are matched by: the name as sent, but
/// for `INBOX`, which servers may spell in any case.
pub(crate) fn key(name: &str) -> &str {
    if name.eq_ignore_ascii_case("INBOX") {
        "INBOX"
    } else {
        name
    }
}

/// One `LIST` entry as a mailbox: its name as the server sent it, decoded
/// from modified UTF-7 unless the session enabled UTF8=ACCEPT. The status
/// is filled in by the caller.
pub(crate) fn describe(entry: &ListEntry, utf8: bool) -> RemoteMailbox {
    RemoteMailbox {
        remote: entry.name.clone(),
        path: path(&entry.name, entry.delimiter, utf8),
        delimiter: entry.delimiter,
        role: role(&entry.name, entry),
        selectable: !(entry.has("\\Noselect") || entry.has("\\NonExistent")),
        subscribed: Some(entry.has("\\Subscribed")),
        shared: false,
        rights: None,
        status: None,
        color: None,
    }
}

/// The decoded name split at the delimiter, outermost first. Empty
/// segments (a trailing delimiter) are dropped; a name that is nothing but
/// delimiters stays whole, so the path is never empty.
fn path(name: &str, delimiter: Option<char>, utf8: bool) -> Vec<String> {
    let decoded = if utf8 {
        name.to_owned()
    } else {
        utf7::decode(name)
    };
    let Some(delimiter) = delimiter else {
        return vec![decoded];
    };
    let segments: Vec<String> = decoded
        .split(delimiter)
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect();
    if segments.is_empty() {
        vec![decoded]
    } else {
        segments
    }
}

/// `INBOX` is the inbox whatever its case; otherwise the first RFC 6154
/// special-use attribute the engine has a role for. `\Flagged` is a view
/// over other folders, not a role.
fn role(name: &str, entry: &ListEntry) -> Option<MailboxRole> {
    if name.eq_ignore_ascii_case("INBOX") {
        return Some(MailboxRole::Inbox);
    }
    const ROLES: [(&str, MailboxRole); 6] = [
        ("\\Sent", MailboxRole::Sent),
        ("\\Drafts", MailboxRole::Drafts),
        ("\\Trash", MailboxRole::Trash),
        ("\\Junk", MailboxRole::Junk),
        ("\\Archive", MailboxRole::Archive),
        ("\\All", MailboxRole::All),
    ];
    ROLES
        .iter()
        .find(|(attribute, _)| entry.has(attribute))
        .map(|(_, role)| *role)
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::{QresyncState, SessionFeatures};
    use fluxmail_proto::MailboxRole;

    use super::{describe, list_command, lsub_command, select_qresync_command};
    use crate::response::ListEntry;

    fn entry(name: &str, delimiter: Option<char>, attributes: &[&str]) -> ListEntry {
        ListEntry {
            lsub: false,
            attributes: attributes.iter().map(|a| (*a).to_owned()).collect(),
            delimiter,
            name: name.to_owned(),
        }
    }

    #[test]
    fn inbox_is_recognized_by_name_in_any_case() {
        for name in ["INBOX", "Inbox", "inbox"] {
            let mailbox = describe(&entry(name, Some('/'), &["\\HasNoChildren"]), false);
            assert_eq!(mailbox.role, Some(MailboxRole::Inbox), "{name}");
            assert!(mailbox.selectable);
        }
        assert_eq!(
            describe(&entry("INBOX/Sub", Some('/'), &[]), false).role,
            None
        );
    }

    #[test]
    fn special_use_attributes_give_roles_all_included() {
        let cases = [
            ("\\Sent", MailboxRole::Sent),
            ("\\Drafts", MailboxRole::Drafts),
            ("\\Trash", MailboxRole::Trash),
            ("\\Junk", MailboxRole::Junk),
            ("\\Archive", MailboxRole::Archive),
            ("\\All", MailboxRole::All),
            ("\\sent", MailboxRole::Sent),
        ];
        for (attribute, role) in cases {
            let mailbox = describe(
                &entry("Anything", Some('/'), &["\\HasNoChildren", attribute]),
                false,
            );
            assert_eq!(mailbox.role, Some(role), "{attribute}");
        }
    }

    #[test]
    fn views_and_plain_folders_have_no_role() {
        assert_eq!(
            describe(&entry("Starred", Some('/'), &["\\Flagged"]), false).role,
            None
        );
        assert_eq!(
            describe(&entry("Receipts", Some('/'), &[]), false).role,
            None
        );
    }

    #[test]
    fn folders_that_only_hold_others_are_not_selectable() {
        for attribute in ["\\Noselect", "\\NonExistent", "\\nonexistent"] {
            assert!(!describe(&entry("Parent", Some('/'), &[attribute]), false).selectable);
        }
    }

    #[test]
    fn names_decode_from_utf7_unless_the_session_takes_utf8() {
        let encoded = entry("Archive/&XfJT0ZAB-", Some('/'), &[]);
        assert_eq!(describe(&encoded, false).path, ["Archive", "已发送"]);
        assert_eq!(describe(&encoded, true).path, ["Archive", "&XfJT0ZAB-"]);
        let utf8 = entry("Archive/已发送", Some('/'), &[]);
        assert_eq!(describe(&utf8, true).path, ["Archive", "已发送"]);
        assert_eq!(describe(&utf8, true).remote, "Archive/已发送");
    }

    #[test]
    fn a_name_of_nothing_but_delimiters_keeps_a_path() {
        assert_eq!(describe(&entry("/", Some('/'), &[]), false).path, ["/"]);
        assert_eq!(describe(&entry("Flat", None, &[]), false).path, ["Flat"]);
        assert_eq!(
            describe(&entry("a.b.", Some('.'), &[]), false).path,
            ["a", "b"]
        );
    }

    #[test]
    fn list_asks_for_what_the_server_can_return() {
        let base = SessionFeatures::default();
        assert_eq!(list_command(base).line(), "LIST \"\" \"*\"");
        let status = SessionFeatures {
            list_status: true,
            ..base
        };
        assert_eq!(
            list_command(status).line(),
            "LIST \"\" \"*\" RETURN (STATUS (MESSAGES UIDNEXT UIDVALIDITY UNSEEN))"
        );
        let everything = SessionFeatures {
            list_status: true,
            list_extended: true,
            special_use: true,
            condstore: true,
            ..base
        };
        assert_eq!(
            list_command(everything).line(),
            "LIST \"\" \"*\" RETURN (SUBSCRIBED SPECIAL-USE STATUS \
(MESSAGES UIDNEXT UIDVALIDITY UNSEEN HIGHESTMODSEQ))"
        );
        assert_eq!(lsub_command().line(), "LSUB \"\" \"*\"");
    }

    #[test]
    fn qresync_select_carries_what_the_client_knows() {
        let known = QresyncState {
            uid_validity: 7,
            mod_seq: 715_194,
            known_uids: Some(1..=500),
        };
        assert_eq!(
            select_qresync_command("INBOX", &known).unwrap().line(),
            "SELECT \"INBOX\" (QRESYNC (7 715194 1:500))"
        );
        let known = QresyncState {
            known_uids: None,
            ..known
        };
        assert_eq!(
            select_qresync_command("INBOX", &known).unwrap().line(),
            "SELECT \"INBOX\" (QRESYNC (7 715194))"
        );
    }
}
