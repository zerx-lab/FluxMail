//! Telling a mailbox's role from its name, for servers that do not announce
//! special-use folders (RFC 6154).

use fluxmail_proto::MailboxRole;

/// The role a mailbox's own name (the last element of its `path`) suggests:
/// the usual English and Chinese names, compared without regard to case. An
/// account has one inbox, at the top: a folder of that name below another
/// (an imported old account's) is an ordinary one.
pub(crate) fn by_name(path: &[String]) -> MailboxRole {
    let Some(name) = path.last() else {
        return MailboxRole::Other;
    };
    match name.trim().to_lowercase().as_str() {
        "inbox" | "收件箱" if path.len() == 1 => MailboxRole::Inbox,
        "drafts" | "draft" | "草稿" | "草稿箱" => MailboxRole::Drafts,
        "sent" | "sent items" | "sent messages" | "sent mail" | "已发送" => MailboxRole::Sent,
        "trash" | "deleted" | "deleted items" | "deleted messages" | "已删除" => {
            MailboxRole::Trash
        }
        "junk" | "spam" | "junk e-mail" | "junk email" | "垃圾邮件" => MailboxRole::Junk,
        "archive" | "archives" | "归档" => MailboxRole::Archive,
        _ => MailboxRole::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn well_known_names_map_to_roles_whatever_their_case() {
        for (name, role) in [
            ("INBOX", MailboxRole::Inbox),
            ("Drafts", MailboxRole::Drafts),
            ("草稿箱", MailboxRole::Drafts),
            ("Sent Items", MailboxRole::Sent),
            ("SENT MESSAGES", MailboxRole::Sent),
            ("已发送", MailboxRole::Sent),
            ("Deleted Messages", MailboxRole::Trash),
            ("已删除", MailboxRole::Trash),
            ("Junk E-mail", MailboxRole::Junk),
            ("spam", MailboxRole::Junk),
            ("垃圾邮件", MailboxRole::Junk),
            ("Archives", MailboxRole::Archive),
            ("归档", MailboxRole::Archive),
            ("Receipts", MailboxRole::Other),
        ] {
            assert_eq!(by_name(&path(&[name])), role, "{name}");
        }
    }

    #[test]
    fn only_the_last_path_element_counts() {
        assert_eq!(by_name(&path(&["INBOX", "Sent"])), MailboxRole::Sent);
        assert_eq!(by_name(&path(&["Sent", "Receipts"])), MailboxRole::Other);
        assert_eq!(by_name(&path(&["Old", "Drafts"])), MailboxRole::Drafts);
        assert_eq!(by_name(&[]), MailboxRole::Other);
    }

    #[test]
    fn an_inbox_below_another_folder_is_an_ordinary_folder() {
        for name in ["Inbox", "收件箱"] {
            assert_eq!(by_name(&path(&[name])), MailboxRole::Inbox, "{name}");
            assert_eq!(
                by_name(&path(&["Old Account", name])),
                MailboxRole::Other,
                "{name}"
            );
        }
    }
}
