//! The address book: contacts kept here, contacts collected from the mail
//! the person sent, and contacts synced with a CardDAV server (RFC 6352).

use serde::{Deserialize, Serialize};

use crate::AccountId;

id!(
    /// A contact in the address book.
    ContactId
);

/// One email address of a contact.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactEmail {
    /// The address as written.
    pub address: String,
    /// What the address is for, lowercase (`work`, `home`, `other`, ...): the
    /// `TYPE` of a vCard `EMAIL`. `None` when the card says nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// One phone number of a contact.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactPhone {
    /// The number as written.
    pub number: String,
    /// What the number is for, lowercase (`cell`, `work`, `home`, ...): the
    /// `TYPE` of a vCard `TEL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// What a person edits about a contact.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactFields {
    /// The name to show (`FN`). May be empty for a contact that is only an
    /// address.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub emails: Vec<ContactEmail>,
    #[serde(default)]
    pub phones: Vec<ContactPhone>,
    #[serde(default)]
    pub organization: String,
    #[serde(default)]
    pub notes: String,
}

/// Where a synced contact lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactSource {
    /// The account whose CardDAV server holds it.
    pub account: AccountId,
    /// The name of the address book on that server.
    pub addressbook: String,
}

/// A contact as the engine keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Contact {
    pub id: ContactId,
    pub fields: ContactFields,
    /// The vCard `UID`, stable across devices and servers.
    pub uid: String,
    /// The engine made this contact from a message the person sent or
    /// answered, and the person has not saved it. Editing a collected
    /// contact saves it.
    pub collected: bool,
    /// How many messages the person sent to this contact.
    pub uses: u32,
    /// When the person last sent it a message, in Unix seconds.
    pub last_used: Option<i64>,
    /// The CardDAV address book the contact is synced with; `None` for a
    /// contact that exists on this device only.
    pub source: Option<ContactSource>,
}

/// The CardDAV server of an account (RFC 6352). Its address books sync with
/// the account's own sync rounds and on request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CardDavSettings {
    /// An `https` URL discovery starts from: a server's address
    /// (`https://dav.example.com`), the path of its CardDAV service, or one
    /// address book. The engine also tries `/.well-known/carddav` (RFC 6764)
    /// on the same host.
    pub url: String,
    /// The login name; `None` is the account's own login name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}
