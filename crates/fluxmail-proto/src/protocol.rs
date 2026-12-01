use serde::{Deserialize, Serialize};

use crate::{
    Account, AccountId, AccountSync, EmailAddress, FlagChange, Mailbox, MessageBody, MessageId,
    MessageScope, MessageSummary, NewAccount, ServerSettings, SyncState,
};

/// A read. The engine answers each with exactly one [`Response`] variant:
/// the one named like the query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Query {
    /// Every account, in the order they were added.
    Accounts,
    /// The servers an address most likely uses: a known provider's, else
    /// what the domain publishes (Mozilla autoconfig). `None` when nothing
    /// is known; the person enters them instead.
    ServerSettings { address: EmailAddress },
    /// Every account's folders, by account in the order they were added.
    Mailboxes,
    /// Up to `limit` messages of `scope`, newest first, older than `before`
    /// when given (the last message of the previous page).
    Messages {
        scope: MessageScope,
        before: Option<MessageId>,
        limit: u32,
    },
    /// A message's content, fetched from the server the first time.
    MessageBody { id: MessageId },
    /// Where every account's synchronization stands.
    SyncStates,
}

/// The answer to a [`Query`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Response {
    Accounts(Vec<Account>),
    ServerSettings(Option<ServerSettings>),
    Mailboxes(Vec<Mailbox>),
    Messages(Vec<MessageSummary>),
    MessageBody(MessageBody),
    SyncStates(Vec<AccountSync>),
}

/// A change request. Accepting it returns nothing; its effect arrives as
/// [`Event`]s, to every subscriber, the sender included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Command {
    AddAccount(NewAccount),
    /// Sets an account's servers and password, after logging in with them
    /// succeeds; the account then syncs. Also how a changed password is
    /// given.
    ConfigureAccount {
        id: AccountId,
        settings: ServerSettings,
        password: String,
    },
    RemoveAccount {
        id: AccountId,
    },
    /// Syncs one account now, or every configured account.
    Sync {
        account: Option<AccountId>,
    },
    /// Changes flags here at once and on the server at the next sync.
    SetFlags {
        messages: Vec<MessageId>,
        change: FlagChange,
    },
}

/// A change to the engine's state, in the order the engine applied it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    AccountAdded(Account),
    /// The account's fields changed; replaces it.
    AccountUpdated(Account),
    AccountRemoved {
        id: AccountId,
    },
    /// The account's whole folder list, replacing what was known of it.
    MailboxesChanged {
        account: AccountId,
        mailboxes: Vec<Mailbox>,
    },
    /// Messages that arrived or changed; each replaces any with its id.
    MessagesUpserted(Vec<MessageSummary>),
    MessagesRemoved {
        ids: Vec<MessageId>,
    },
    SyncStateChanged(AccountSync),
}

impl Event {
    /// The event that says `account` is now in `state`.
    pub fn sync_state(account: AccountId, state: SyncState) -> Self {
        Self::SyncStateChanged(AccountSync { account, state })
    }
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;

    use super::*;
    use crate::{
        Attachment, Correspondent, Endpoint, Failure, FailureKind, MailboxId, MailboxRole,
        MessageFlags, Security,
    };

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) {
        let json = serde_json::to_string(value).unwrap();
        let back: T = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, value, "through {json}");
    }

    fn address() -> EmailAddress {
        EmailAddress::parse("ada@example.com").unwrap()
    }

    fn settings() -> ServerSettings {
        ServerSettings {
            incoming: Endpoint {
                host: "imap.example.com".to_owned(),
                port: 993,
                security: Security::Tls,
            },
            outgoing: Endpoint {
                host: "smtp.example.com".to_owned(),
                port: 587,
                security: Security::StartTls,
            },
            username: "ada@example.com".to_owned(),
        }
    }

    fn account() -> Account {
        Account {
            id: AccountId::new(7),
            display_name: "Ada".to_owned(),
            address: address(),
            settings: Some(settings()),
        }
    }

    fn mailbox() -> Mailbox {
        Mailbox {
            id: MailboxId::new(3),
            account: AccountId::new(7),
            path: vec!["Work".to_owned(), "账单".to_owned()],
            role: MailboxRole::Other,
            total: 12,
            unread: 2,
        }
    }

    fn summary() -> MessageSummary {
        MessageSummary {
            id: MessageId::new(9),
            account: AccountId::new(7),
            mailbox: MailboxId::new(3),
            subject: "Notes".to_owned(),
            from: Some(Correspondent {
                name: Some("Bob".to_owned()),
                address: "bob@example.org".to_owned(),
            }),
            to: vec![Correspondent {
                name: None,
                address: "ada@example.com".to_owned(),
            }],
            date: 1_764_547_200,
            flags: MessageFlags {
                seen: true,
                ..MessageFlags::default()
            },
            size: 2048,
            preview: Some("Hello".to_owned()),
        }
    }

    #[test]
    fn every_message_survives_json() {
        let id = MessageId::new(9);
        round_trip(&Query::Accounts);
        round_trip(&Query::ServerSettings { address: address() });
        round_trip(&Query::Mailboxes);
        round_trip(&Query::Messages {
            scope: MessageScope::Role(MailboxRole::Inbox),
            before: Some(id),
            limit: 50,
        });
        round_trip(&Query::MessageBody { id });
        round_trip(&Query::SyncStates);

        round_trip(&Response::Accounts(vec![account()]));
        round_trip(&Response::ServerSettings(Some(settings())));
        round_trip(&Response::Mailboxes(vec![mailbox()]));
        round_trip(&Response::Messages(vec![summary()]));
        round_trip(&Response::MessageBody(MessageBody {
            id,
            cc: Vec::new(),
            reply_to: Vec::new(),
            text: Some("Hello".to_owned()),
            html: None,
            attachments: vec![Attachment {
                name: Some("a.pdf".to_owned()),
                mime_type: "application/pdf".to_owned(),
                size: 10,
            }],
        }));
        round_trip(&Response::SyncStates(vec![AccountSync {
            account: AccountId::new(7),
            state: SyncState::Failed(Failure::new(FailureKind::Unauthenticated, "refused")),
        }]));

        round_trip(&Command::AddAccount(NewAccount {
            display_name: "Ada".to_owned(),
            address: address(),
        }));
        round_trip(&Command::ConfigureAccount {
            id: AccountId::new(7),
            settings: settings(),
            password: "secret".to_owned(),
        });
        round_trip(&Command::RemoveAccount {
            id: AccountId::new(7),
        });
        round_trip(&Command::Sync { account: None });
        round_trip(&Command::SetFlags {
            messages: vec![id],
            change: FlagChange {
                seen: Some(true),
                flagged: None,
            },
        });

        round_trip(&Event::AccountAdded(account()));
        round_trip(&Event::AccountUpdated(account()));
        round_trip(&Event::AccountRemoved {
            id: AccountId::new(7),
        });
        round_trip(&Event::MailboxesChanged {
            account: AccountId::new(7),
            mailboxes: vec![mailbox()],
        });
        round_trip(&Event::MessagesUpserted(vec![summary()]));
        round_trip(&Event::MessagesRemoved { ids: vec![id] });
        round_trip(&Event::sync_state(AccountId::new(7), SyncState::Syncing));
    }

    #[test]
    fn wire_format_is_adjacently_tagged() {
        let json = serde_json::to_value(Command::RemoveAccount {
            id: AccountId::new(7),
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "type": "remove_account", "data": { "id": 7 } })
        );
    }
}
