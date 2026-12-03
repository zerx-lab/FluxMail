//! Who may do what in a shared mailbox: access control lists (IMAP ACL,
//! RFC 4314).

use serde::{Deserialize, Serialize};

/// What one identifier may do in a mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AclEntry {
    /// Who the rights belong to: a user name, a group (`$staff`), `anyone`
    /// or `authuser`, as the server names it. A leading `-` makes the
    /// entry a negative one: the rights are taken away from the identifier.
    pub identifier: String,
    /// The rights, as RFC 4314 letters in the server's order (`lrswipkxtea`:
    /// lookup, read, keep seen, write, insert, post, create, delete
    /// mailbox, delete messages, expunge, administer).
    pub rights: String,
}

/// What a server lets an identifier have in a mailbox (`LISTRIGHTS`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AclRights {
    /// The rights the identifier always has there, which no change takes
    /// away: letters.
    pub required: String,
    /// Groups of rights that can be given or taken away only together:
    /// each string holds the letters of one group.
    pub optional: Vec<String>,
}
