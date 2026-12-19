use serde::{Deserialize, Serialize};

use crate::KeywordHue;

id!(
    /// A tag, as the engine numbers it.
    TagId
);

/// A name and a color the person puts on messages of any account
/// ([`Command::SetTags`](crate::Command::SetTags)), listed across accounts
/// in the sidebar.
///
/// The engine keeps tags on this device, so every account can hold them,
/// POP3 and servers that keep no keywords included. Where the account's
/// server can hold it, the engine also sets the tag's name on the message
/// there: as an IMAP or JMAP keyword when the name is a valid keyword
/// (printable ASCII without spaces or `(){%*"\]`, not starting with `\`),
/// as an Outlook category under any name, and as a Gmail label. A message
/// whose server holds the name (set by another device or client) carries
/// the tag too: see [`MailView::Tag`](crate::MailView::Tag).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub id: TagId,
    /// Trimmed, not empty, unique regardless of case.
    pub name: String,
    pub color: KeywordHue,
}

/// Whether `name` can travel as an IMAP or JMAP keyword (RFC 3501 `atom`,
/// RFC 8621 section 4.1.1): printable ASCII, none of `(){%*"\]` or space,
/// and not a system flag (`\`).
pub fn is_keyword_atom(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !br#"(){%*"\]"#.contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::is_keyword_atom;

    #[test]
    fn keyword_atoms_are_printable_ascii_without_specials() {
        assert!(is_keyword_atom("Design"));
        assert!(is_keyword_atom("$label1"));
        assert!(is_keyword_atom("to-do_2"));
        assert!(!is_keyword_atom(""));
        assert!(!is_keyword_atom("two words"));
        assert!(!is_keyword_atom("工作"));
        assert!(!is_keyword_atom("\\Seen"));
        assert!(!is_keyword_atom("a]b"));
        assert!(!is_keyword_atom("a\"b"));
        assert!(!is_keyword_atom("a%b"));
    }
}
