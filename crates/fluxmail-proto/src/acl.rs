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
    /// The rights no letter stands for, as the server names them: a JMAP
    /// server's own, and those of a group it grants only in part. No change
    /// of `rights` touches them.
    pub others: Vec<String>,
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

/// A principal of a JMAP server (RFC 9670): a person, group, resource or
/// place a mailbox can be shared with. The `id` is the identifier of the
/// [`AclEntry`] a JMAP mailbox's list holds.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SharingPrincipal {
    pub id: String,
    pub kind: PrincipalKind,
    pub name: String,
    /// The principal's main address, when it has one.
    pub email: Option<String>,
}

/// What a [`SharingPrincipal`] is, as its server types it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    Individual,
    Group,
    Resource,
    Location,
    Other,
}
