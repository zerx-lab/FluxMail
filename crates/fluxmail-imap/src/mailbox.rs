//! Mailbox commands and their answers as the engine sees them: `LIST` (with
//! `STATUS` inside when the server can), `STATUS` and `SELECT`.
//!
//! The answers are read with `imap-proto` here, not with the `imap`
//! crate's types: those cannot carry the `RETURN` options, `CONDSTORE`
//! parameters or `HIGHESTMODSEQ` of the commands below, and one of them
//! panics on an untagged `NO` while selecting.

use std::borrow::Cow;
use std::collections::HashMap;

use fluxmail_engine::{MailboxStatus, RemoteError, RemoteMailbox, SelectedMailbox};
use fluxmail_proto::MailboxRole;
use imap_proto::{MailboxDatum, NameAttribute, Response, ResponseCode, Status, StatusAttribute};

use crate::error::protocol;
use crate::login::Extensions;
use crate::utf7;

/// `name` as an IMAP quoted string (RFC 3501 section 4.3).
pub(crate) fn quote(name: &str) -> Result<String, RemoteError> {
    if name.contains(['\0', '\r', '\n']) {
        return Err(protocol(
            "a mailbox name cannot hold a NUL or line break character",
        ));
    }
    let mut quoted = String::with_capacity(name.len() + 2);
    quoted.push('"');
    for character in name.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    Ok(quoted)
}

/// What `STATUS` is asked for: enough to tell whether a mailbox changed.
fn status_items(extensions: Extensions) -> &'static str {
    if extensions.condstore {
        "(MESSAGES UIDNEXT UIDVALIDITY UNSEEN HIGHESTMODSEQ)"
    } else {
        "(MESSAGES UIDNEXT UIDVALIDITY UNSEEN)"
    }
}

/// Every mailbox, with `STATUS` answers in the same round trip when the
/// server has LIST-STATUS (RFC 5819); `RETURN (SPECIAL-USE)` too when it
/// has that, so roles do not depend on a server volunteering them.
pub(crate) fn list_command(extensions: Extensions) -> String {
    if !extensions.list_status {
        return String::from("LIST \"\" \"*\"");
    }
    let special_use = if extensions.special_use {
        "SPECIAL-USE "
    } else {
        ""
    };
    format!(
        "LIST \"\" \"*\" RETURN ({special_use}STATUS {})",
        status_items(extensions)
    )
}

pub(crate) fn status_command(remote: &str, extensions: Extensions) -> Result<String, RemoteError> {
    Ok(format!(
        "STATUS {} {}",
        quote(remote)?,
        status_items(extensions)
    ))
}

/// `SELECT`, with the `CONDSTORE` parameter (RFC 7162) when the server has
/// it, which makes it report `HIGHESTMODSEQ`.
pub(crate) fn select_command(remote: &str, extensions: Extensions) -> Result<String, RemoteError> {
    let condstore = if extensions.condstore {
        " (CONDSTORE)"
    } else {
        ""
    };
    Ok(format!("SELECT {}{condstore}", quote(remote)?))
}

/// The untagged answers of a command, in order. A line that cannot be
/// parsed ends the walk with an error: past it nothing can be trusted.
fn responses(answer: &[u8]) -> impl Iterator<Item = Result<Response<'_>, RemoteError>> {
    let mut rest = answer;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        Some(match imap_proto::parser::parse_response(rest) {
            Ok((after, response)) => {
                rest = after;
                Ok(response)
            }
            Err(_) => {
                rest = &[];
                Err(protocol("the server sent an answer that cannot be read"))
            }
        })
    })
}

/// The mailboxes of a `LIST` answer, each with the `STATUS` the server
/// sent for it when there was one.
pub(crate) fn parse_list(answer: &[u8]) -> Result<Vec<RemoteMailbox>, RemoteError> {
    let mut mailboxes = Vec::new();
    let mut statuses = HashMap::new();
    for response in responses(answer) {
        match response? {
            Response::MailboxData(MailboxDatum::List {
                name_attributes,
                delimiter,
                name,
            }) => mailboxes.push(describe(
                &unquote(&name),
                delimiter.as_deref().map(unquote).as_deref(),
                &name_attributes,
            )),
            Response::MailboxData(MailboxDatum::Status { mailbox, status }) => {
                // A server that leaves out an item we asked for gets no
                // status: the engine asks for it again with `STATUS`.
                if let Ok(status) = status_of(&status) {
                    statuses.insert(key(&unquote(&mailbox)).to_owned(), status);
                }
            }
            _ => {}
        }
    }
    if !statuses.is_empty() {
        for mailbox in &mut mailboxes {
            mailbox.status = statuses.get(key(&mailbox.remote)).copied();
        }
    }
    Ok(mailboxes)
}

/// The `STATUS` answer of a `STATUS` command.
pub(crate) fn parse_status(answer: &[u8]) -> Result<MailboxStatus, RemoteError> {
    for response in responses(answer) {
        if let Response::MailboxData(MailboxDatum::Status { status, .. }) = response? {
            return status_of(&status)
                .map_err(|missing| protocol(format!("the server did not report {missing}")));
        }
    }
    Err(protocol("the server sent no STATUS answer"))
}

/// What a successful `SELECT` told: everything but the mailbox's flags.
pub(crate) fn parse_select(answer: &[u8]) -> Result<SelectedMailbox, RemoteError> {
    let mut uid_validity = None;
    let mut uid_next = None;
    let mut highest_mod_seq = None;
    let mut exists = 0;
    for response in responses(answer) {
        match response? {
            Response::Data {
                status: Status::Ok,
                code: Some(code),
                ..
            } => match code {
                ResponseCode::UidValidity(value) => uid_validity = Some(value),
                ResponseCode::UidNext(value) => uid_next = Some(value),
                ResponseCode::HighestModSeq(value) => highest_mod_seq = Some(value),
                _ => {}
            },
            Response::MailboxData(MailboxDatum::Exists(count)) => exists = count,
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

/// The status of a `STATUS` answer's attributes, or the first of the items
/// FluxMail needs that is missing.
fn status_of(attributes: &[StatusAttribute]) -> Result<MailboxStatus, &'static str> {
    let mut uid_validity = None;
    let mut uid_next = None;
    let mut exists = None;
    let mut unseen = None;
    let mut highest_mod_seq = None;
    for attribute in attributes {
        match attribute {
            StatusAttribute::UidValidity(value) => uid_validity = Some(*value),
            StatusAttribute::UidNext(value) => uid_next = Some(*value),
            StatusAttribute::Messages(value) => exists = Some(*value),
            StatusAttribute::Unseen(value) => unseen = Some(*value),
            StatusAttribute::HighestModSeq(value) => highest_mod_seq = Some(*value),
            _ => {}
        }
    }
    Ok(MailboxStatus {
        uid_validity: uid_validity.ok_or("UIDVALIDITY")?,
        uid_next,
        exists: exists.ok_or("MESSAGES")?,
        unseen: unseen.ok_or("UNSEEN")?,
        highest_mod_seq,
    })
}

/// A name or delimiter as `imap-proto` hands it over: the text between a
/// quoted string's quotes, with its `\\` and `\"` escapes still in place.
fn unquote(text: &str) -> Cow<'_, str> {
    if !text.contains('\\') {
        return Cow::Borrowed(text);
    }
    let mut plain = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        match (character, characters.clone().next()) {
            ('\\', Some(escaped @ ('\\' | '"'))) => {
                plain.push(escaped);
                characters.next();
            }
            _ => plain.push(character),
        }
    }
    Cow::Owned(plain)
}

/// What `LIST` and `STATUS` answers are matched by: the name as sent, but
/// for `INBOX`, which servers may spell in any case.
fn key(name: &str) -> &str {
    if name.eq_ignore_ascii_case("INBOX") {
        "INBOX"
    } else {
        name
    }
}

/// One `LIST` entry: `name` as the server sent it (modified UTF-7),
/// the hierarchy `delimiter` (`None` for a flat namespace) and its
/// `attributes`. The status is filled in by the caller.
pub(crate) fn describe(
    name: &str,
    delimiter: Option<&str>,
    attributes: &[NameAttribute<'_>],
) -> RemoteMailbox {
    RemoteMailbox {
        remote: name.to_owned(),
        path: path(name, delimiter),
        role: role(name, attributes),
        selectable: selectable(attributes),
        status: None,
    }
}

/// The decoded name split at the delimiter, outermost first. Empty
/// segments (a trailing delimiter) are dropped; a name that is nothing but
/// delimiters stays whole, so the path is never empty.
fn path(name: &str, delimiter: Option<&str>) -> Vec<String> {
    let decoded = utf7::decode(name);
    let Some(delimiter) = delimiter.filter(|delimiter| !delimiter.is_empty()) else {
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
/// special-use attribute the engine has a role for. `\All` and `\Flagged`
/// are views over other folders, not roles.
fn role(name: &str, attributes: &[NameAttribute<'_>]) -> Option<MailboxRole> {
    if name.eq_ignore_ascii_case("INBOX") {
        return Some(MailboxRole::Inbox);
    }
    attributes.iter().find_map(|attribute| match attribute {
        NameAttribute::Sent => Some(MailboxRole::Sent),
        NameAttribute::Drafts => Some(MailboxRole::Drafts),
        NameAttribute::Trash => Some(MailboxRole::Trash),
        NameAttribute::Junk => Some(MailboxRole::Junk),
        NameAttribute::Archive => Some(MailboxRole::Archive),
        _ => None,
    })
}

/// `\Noselect` and `\NonExistent` (RFC 5258) mark names that only hold
/// other folders or no longer exist.
fn selectable(attributes: &[NameAttribute<'_>]) -> bool {
    !attributes.iter().any(|attribute| match attribute {
        NameAttribute::NoSelect => true,
        NameAttribute::Extension(extension) => extension.eq_ignore_ascii_case("\\NonExistent"),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use fluxmail_proto::MailboxRole;
    use imap_proto::NameAttribute;

    use super::{describe, list_command, select_command, status_command, unquote};
    use crate::login::Extensions;

    fn extension(name: &'static str) -> NameAttribute<'static> {
        NameAttribute::Extension(Cow::Borrowed(name))
    }

    #[test]
    fn inbox_is_recognized_by_name_in_any_case() {
        for name in ["INBOX", "Inbox", "inbox"] {
            let mailbox = describe(name, Some("/"), &[extension("\\HasNoChildren")]);
            assert_eq!(mailbox.role, Some(MailboxRole::Inbox), "{name}");
            assert!(mailbox.selectable);
        }
        assert_eq!(describe("INBOX/Sub", Some("/"), &[]).role, None);
    }

    #[test]
    fn special_use_attributes_give_roles() {
        let cases = [
            (NameAttribute::Sent, MailboxRole::Sent),
            (NameAttribute::Drafts, MailboxRole::Drafts),
            (NameAttribute::Trash, MailboxRole::Trash),
            (NameAttribute::Junk, MailboxRole::Junk),
            (NameAttribute::Archive, MailboxRole::Archive),
        ];
        for (attribute, role) in cases {
            let mailbox = describe(
                "Anything",
                Some("/"),
                &[extension("\\HasNoChildren"), attribute],
            );
            assert_eq!(mailbox.role, Some(role));
        }
    }

    #[test]
    fn views_over_other_folders_and_plain_folders_have_no_role() {
        assert_eq!(
            describe("All Mail", Some("/"), &[NameAttribute::All]).role,
            None
        );
        assert_eq!(
            describe("Starred", Some("/"), &[NameAttribute::Flagged]).role,
            None
        );
        assert_eq!(describe("Receipts", Some("/"), &[]).role, None);
    }

    #[test]
    fn noselect_and_nonexistent_are_not_selectable() {
        assert!(!describe("Work", Some("/"), &[NameAttribute::NoSelect]).selectable);
        assert!(!describe("Gone", Some("/"), &[extension("\\NonExistent")]).selectable);
        assert!(!describe("Gone", Some("/"), &[extension("\\nonexistent")]).selectable);
        assert!(describe("Work", Some("/"), &[NameAttribute::Marked]).selectable);
    }

    #[test]
    fn names_decode_and_split_at_the_delimiter() {
        let mailbox = describe("Work/&XfJT0ZAB-/2024", Some("/"), &[]);
        assert_eq!(mailbox.remote, "Work/&XfJT0ZAB-/2024");
        assert_eq!(mailbox.path, ["Work", "已发送", "2024"]);
        assert_eq!(
            describe("INBOX.Sent", Some("."), &[]).path,
            ["INBOX", "Sent"]
        );
    }

    #[test]
    fn a_flat_namespace_is_one_segment() {
        assert_eq!(describe("A/B", None, &[]).path, ["A/B"]);
        assert_eq!(describe("A.B", Some(""), &[]).path, ["A.B"]);
    }

    #[test]
    fn paths_are_never_empty() {
        assert_eq!(describe("Folder/", Some("/"), &[]).path, ["Folder"]);
        assert_eq!(describe("/", Some("/"), &[]).path, ["/"]);
    }

    fn extensions(condstore: bool, list_status: bool, special_use: bool) -> Extensions {
        Extensions {
            condstore,
            list_status,
            special_use,
            ..Extensions::default()
        }
    }

    #[test]
    fn list_asks_for_statuses_only_from_servers_that_can_give_them() {
        assert_eq!(
            list_command(extensions(true, false, true)),
            "LIST \"\" \"*\""
        );
        assert_eq!(
            list_command(extensions(false, true, false)),
            "LIST \"\" \"*\" RETURN (STATUS (MESSAGES UIDNEXT UIDVALIDITY UNSEEN))"
        );
        assert_eq!(
            list_command(extensions(false, true, true)),
            "LIST \"\" \"*\" RETURN (SPECIAL-USE STATUS (MESSAGES UIDNEXT UIDVALIDITY UNSEEN))"
        );
        assert_eq!(
            list_command(extensions(true, true, true)),
            "LIST \"\" \"*\" RETURN (SPECIAL-USE STATUS (MESSAGES UIDNEXT UIDVALIDITY UNSEEN HIGHESTMODSEQ))"
        );
    }

    #[test]
    fn highestmodseq_is_only_asked_of_condstore_servers() {
        assert_eq!(
            status_command("Sent", extensions(false, false, false)).unwrap(),
            "STATUS \"Sent\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN)"
        );
        assert_eq!(
            status_command("Sent", extensions(true, false, false)).unwrap(),
            "STATUS \"Sent\" (MESSAGES UIDNEXT UIDVALIDITY UNSEEN HIGHESTMODSEQ)"
        );
        assert_eq!(
            select_command("Sent", extensions(false, false, false)).unwrap(),
            "SELECT \"Sent\""
        );
        assert_eq!(
            select_command("Sent", extensions(true, false, false)).unwrap(),
            "SELECT \"Sent\" (CONDSTORE)"
        );
    }

    #[test]
    fn escapes_of_quoted_strings_are_removed_once() {
        assert_eq!(unquote("plain"), "plain");
        assert_eq!(unquote(r#"a\"b"#), "a\"b");
        assert_eq!(unquote(r"a\\b"), r"a\b");
        // An escaped backslash followed by an escaped quote.
        assert_eq!(unquote(r#"a\\\"b"#), r#"a\"b"#);
        // A backslash that escapes nothing (a literal's) stays.
        assert_eq!(unquote(r"a\nb"), r"a\nb");
    }
}
