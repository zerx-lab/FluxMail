use serde::{Deserialize, Serialize};

use crate::{
    Account, AccountId, AccountSync, Bytes, Draft, EmailAddress, Failure, FlagChange, Identity,
    IdentityFields, IdentityId, KeyId, KeyImport, KeyInfo, Mailbox, MailboxId, MessageBody,
    MessageId, MessageScope, MessageSource, MessageSummary, NewAccount, OAuthProvider, OutboxId,
    OutboxItem, PartId, Quota, Search, ServerSettings, SieveScript, SyncState, ThreadId,
    ThreadSummary,
};

/// A read. The engine answers each with exactly one [`Response`] variant:
/// the one named like the query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Query {
    /// Every account, in the order they were added.
    Accounts,
    /// The servers an address most likely uses: a known provider's, else
    /// what the domain publishes (Mozilla autoconfig, DNS SRV, Microsoft
    /// autodiscover, JMAP well-known). `None` when nothing is known; the
    /// person enters them instead.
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
    /// Up to `limit` conversations of `scope`, the newest activity first,
    /// older than `before` when given (the last of the previous page).
    Threads {
        scope: MessageScope,
        before: Option<ThreadId>,
        limit: u32,
    },
    /// Every stored message of a conversation, oldest first, across the
    /// account's folders.
    Thread { id: ThreadId },
    /// A message's content, fetched from the server the first time.
    MessageBody { id: MessageId },
    /// A message's raw source, fetched from the server the first time.
    MessageSource { id: MessageId },
    /// One part of a message, decoded (an attachment, an inline image),
    /// fetched from the server the first time.
    Attachment { message: MessageId, part: PartId },
    /// Messages matching a search, newest first.
    Search(Search),
    /// Where every account's synchronization stands.
    SyncStates,
    /// Every account's identities, by account then as added.
    Identities,
    /// Every message waiting to be sent or stored as a draft, oldest first.
    Outbox,
    /// Every key and certificate held.
    Keys,
    /// A key's or certificate's public part: armored OpenPGP or PEM X.509.
    ExportKey { id: KeyId },
    /// The account's Sieve scripts, read from its ManageSieve server.
    SieveScripts { account: AccountId },
    /// The account's quotas, read from its server.
    Quota { account: AccountId },
}

/// The answer to a [`Query`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Response {
    Accounts(Vec<Account>),
    ServerSettings(Option<ServerSettings>),
    Mailboxes(Vec<Mailbox>),
    Messages(Vec<MessageSummary>),
    Threads(Vec<ThreadSummary>),
    Thread(Vec<MessageSummary>),
    MessageBody(MessageBody),
    MessageSource(MessageSource),
    Attachment(Bytes),
    Search(Vec<MessageSummary>),
    SyncStates(Vec<AccountSync>),
    Identities(Vec<Identity>),
    Outbox(Vec<OutboxItem>),
    Keys(Vec<KeyInfo>),
    ExportKey(String),
    SieveScripts(Vec<SieveScript>),
    Quota(Vec<Quota>),
}

/// A change request. Accepting it returns nothing; its effect arrives as
/// [`Event`]s, to every subscriber, the sender included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Command {
    AddAccount(NewAccount),
    /// Sets an account's servers, after signing in with them succeeds; the
    /// account then syncs. `secret` is the password or token the settings'
    /// [`Auth`](crate::Auth) takes, and must be `None` for OAuth 2.0, whose
    /// grant [`Command::Authorize`] obtained first. Also how a changed
    /// password is given.
    ConfigureAccount {
        id: AccountId,
        settings: ServerSettings,
        secret: Option<String>,
    },
    RemoveAccount {
        id: AccountId,
    },
    /// Starts signing the account in with an OAuth 2.0 provider: the engine
    /// answers with [`Event::AuthorizationRequested`], whose URL the client
    /// opens in a browser. The provider's answer reaches the engine on its
    /// own (a loopback redirect) or through
    /// [`Command::CompleteAuthorization`]; either ends in
    /// [`Event::AuthorizationCompleted`] or [`Event::AuthorizationFailed`].
    Authorize {
        account: AccountId,
        provider: OAuthProvider,
    },
    /// Hands the engine the redirect URL the provider sent the browser to,
    /// when the client caught it (a custom-scheme redirect, a pasted URL).
    CompleteAuthorization {
        account: AccountId,
        redirect_url: String,
    },
    /// Syncs one account now, or every configured account.
    Sync {
        account: Option<AccountId>,
    },
    /// Downloads up to `count` messages older than the oldest stored one of
    /// the mailbox.
    FetchOlder {
        mailbox: MailboxId,
        count: u32,
    },
    /// Changes flags and keywords here at once and on the server at the
    /// next sync.
    SetFlags {
        messages: Vec<MessageId>,
        change: FlagChange,
    },
    /// Moves messages to another folder of their account.
    MoveMessages {
        messages: Vec<MessageId>,
        to: MailboxId,
    },
    /// Copies messages to another folder of their account.
    CopyMessages {
        messages: Vec<MessageId>,
        to: MailboxId,
    },
    /// Moves messages to their account's trash, or deletes them for good
    /// when `permanently`, when they are in the trash already, or when the
    /// account has no trash.
    DeleteMessages {
        messages: Vec<MessageId>,
        permanently: bool,
    },
    /// Marks messages as junk (moving them to the junk folder, `$Junk`) or
    /// as not junk (back to the inbox, `$NotJunk`).
    MarkJunk {
        messages: Vec<MessageId>,
        junk: bool,
    },
    CreateMailbox {
        account: AccountId,
        parent: Option<MailboxId>,
        name: String,
    },
    /// Renames a folder or moves it under another parent (`None`: the top).
    RenameMailbox {
        id: MailboxId,
        parent: Option<MailboxId>,
        name: String,
    },
    /// Deletes a folder with its messages.
    DeleteMailbox {
        id: MailboxId,
    },
    /// Deletes every message of a folder for good (emptying the trash).
    EmptyMailbox {
        id: MailboxId,
    },
    SetSubscribed {
        id: MailboxId,
        subscribed: bool,
    },
    AddIdentity {
        account: AccountId,
        fields: IdentityFields,
    },
    UpdateIdentity {
        id: IdentityId,
        fields: IdentityFields,
    },
    /// Removes an alias; an account's last identity cannot be removed.
    RemoveIdentity {
        id: IdentityId,
    },
    /// Queues a message for sending. `replaces` is the saved draft it was
    /// written from, deleted once it is sent.
    SendMessage {
        draft: Draft,
        replaces: Option<MessageId>,
    },
    /// Queues a send with an undo window of 1 through 86400 seconds.
    /// A capable JMAP server can hold the submission; other accounts hold it locally.
    SendWithUndo {
        draft: Draft,
        replaces: Option<MessageId>,
        seconds: u32,
    },
    /// Queues a message for storing among the drafts, replacing `replaces`.
    SaveDraft {
        draft: Draft,
        replaces: Option<MessageId>,
    },
    /// Drops an unclaimed local send or requests cancellation of a server-held submission.
    /// For server-held mail, acceptance of this command only queues the cancellation request.
    CancelOutgoing {
        id: OutboxId,
    },
    /// Tries a failed outbox entry again now.
    RetryOutgoing {
        id: OutboxId,
    },
    /// Sends the read receipt a message asks for (RFC 8098).
    SendReceipt {
        message: MessageId,
    },
    /// Leaves the mailing list a message came from: a one-click POST (RFC
    /// 8058) or a mail to its `mailto:` address.
    Unsubscribe {
        message: MessageId,
    },
    ImportKey(KeyImport),
    /// Generates an OpenPGP key (Ed25519 / X25519) for the account's
    /// default identity.
    GenerateKey {
        account: AccountId,
    },
    RemoveKey {
        id: KeyId,
    },
    /// Stores a Sieve script on the account's ManageSieve server; makes it
    /// the active one when `script.active`.
    PutSieveScript {
        account: AccountId,
        script: SieveScript,
    },
    DeleteSieveScript {
        account: AccountId,
        name: String,
    },
    /// Makes a script the active one, or deactivates every script (`None`).
    ActivateSieveScript {
        account: AccountId,
        name: Option<String>,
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
    /// The account's whole identity list, replacing what was known of it.
    IdentitiesChanged {
        account: AccountId,
        identities: Vec<Identity>,
    },
    /// The whole outbox, replacing what was known of it.
    OutboxChanged(Vec<OutboxItem>),
    /// A queued message was sent and has left the outbox.
    MessageSent {
        id: OutboxId,
        account: AccountId,
    },
    /// The send was canceled locally before submission or confirmed canceled by its server.
    OutgoingCanceled {
        id: OutboxId,
        account: AccountId,
    },
    /// A draft was stored on the server (or, for POP3, here) as `message`.
    DraftSaved {
        id: OutboxId,
        compose: crate::ComposeId,
        message: MessageId,
    },
    /// Every key and certificate held, replacing what was known.
    KeysChanged(Vec<KeyInfo>),
    /// The client opens `url` in a browser for the person to grant access.
    AuthorizationRequested {
        account: AccountId,
        provider: OAuthProvider,
        url: String,
    },
    /// The grant is kept; the account can be configured with OAuth 2.0.
    AuthorizationCompleted {
        account: AccountId,
        provider: OAuthProvider,
    },
    AuthorizationFailed {
        account: AccountId,
        failure: Failure,
    },
    /// The account's whole Sieve script list, after a change made here.
    SieveScriptsChanged {
        account: AccountId,
        scripts: Vec<SieveScript>,
    },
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
        Attachment, AttachmentContent, Auth, ComposeId, Correspondent, CryptoScheme, Endpoint,
        FailureKind, ImapSettings, JmapSettings, KeyOrigin, MailboxRole, MessageFlags,
        MessageSecurity, NewAttachment, OutboxKind, OutboxState, Pop3Settings, Protection,
        QuotaResource, SearchCriteria, SearchScope, Security, Signature, SignatureStatus,
        Unsubscribe,
    };

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) {
        let json = serde_json::to_string(value).unwrap();
        let back: T = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, value, "through {json}");
    }

    fn address() -> EmailAddress {
        EmailAddress::parse("ada@example.com").unwrap()
    }

    fn endpoint(host: &str, port: u16, security: Security) -> Endpoint {
        Endpoint {
            host: host.to_owned(),
            port,
            security,
        }
    }

    fn settings() -> ServerSettings {
        ServerSettings::Imap(ImapSettings {
            incoming: endpoint("imap.example.com", 993, Security::Tls),
            outgoing: endpoint("smtp.example.com", 587, Security::StartTls),
            username: "ada@example.com".to_owned(),
            auth: Auth::Password,
            sieve: Some(endpoint("imap.example.com", 4190, Security::StartTls)),
        })
    }

    fn stored_account() -> Account {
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
            subscribed: true,
            selectable: true,
        }
    }

    fn person(address: &str) -> Correspondent {
        Correspondent {
            name: None,
            address: address.to_owned(),
        }
    }

    fn summary() -> MessageSummary {
        MessageSummary {
            id: MessageId::new(9),
            account: AccountId::new(7),
            mailbox: MailboxId::new(3),
            thread: ThreadId::new(4),
            subject: "Notes".to_owned(),
            from: Some(Correspondent {
                name: Some("Bob".to_owned()),
                address: "bob@example.org".to_owned(),
            }),
            to: vec![person("ada@example.com")],
            cc: Vec::new(),
            date: 1_764_547_200,
            flags: MessageFlags {
                seen: true,
                ..MessageFlags::default()
            },
            keywords: vec!["$label1".to_owned()],
            size: 2048,
            has_attachments: true,
            preview: Some("Hello".to_owned()),
        }
    }

    fn identity() -> Identity {
        Identity {
            id: IdentityId::new(2),
            account: AccountId::new(7),
            name: "Ada".to_owned(),
            address: address(),
            reply_to: None,
            signature: "-- \nAda".to_owned(),
            is_default: true,
        }
    }

    fn fields() -> IdentityFields {
        IdentityFields {
            name: "Ada L.".to_owned(),
            address: address(),
            reply_to: Some(address()),
            signature: String::new(),
            is_default: false,
        }
    }

    fn draft() -> Draft {
        Draft {
            compose: ComposeId(11),
            account: AccountId::new(7),
            identity: None,
            to: vec![person("bob@example.org")],
            cc: Vec::new(),
            bcc: vec![person("eve@example.org")],
            subject: "Re: Notes".to_owned(),
            text: Some("Thanks".to_owned()),
            html: Some("<p>Thanks <img src=\"cid:logo\"></p>".to_owned()),
            attachments: vec![
                NewAttachment {
                    name: "logo.png".to_owned(),
                    mime_type: "image/png".to_owned(),
                    content_id: Some("logo".to_owned()),
                    content: AttachmentContent::Bytes(Bytes(vec![137, 80, 78, 71])),
                },
                NewAttachment {
                    name: "a.pdf".to_owned(),
                    mime_type: String::new(),
                    content_id: None,
                    content: AttachmentContent::Part {
                        message: MessageId::new(9),
                        part: PartId("2".to_owned()),
                    },
                },
            ],
            reply_of: Some(MessageId::new(9)),
            forward_of: None,
            request_receipt: true,
            protection: Some(Protection {
                scheme: CryptoScheme::OpenPgp,
                sign: true,
                encrypt: false,
            }),
        }
    }

    fn outbox_item() -> OutboxItem {
        OutboxItem {
            id: OutboxId::new(5),
            compose: ComposeId(11),
            account: AccountId::new(7),
            kind: OutboxKind::Send,
            subject: "Re: Notes".to_owned(),
            to: vec![person("bob@example.org")],
            queued_at: 1_764_547_300,
            state: OutboxState::Failed(Failure::new(FailureKind::Unavailable, "offline")),
            undo: Some(crate::SendUndo {
                until: 1_764_547_320,
                cancellation_requested: true,
            }),
        }
    }

    fn key() -> KeyInfo {
        KeyInfo {
            id: KeyId::new(1),
            scheme: CryptoScheme::Smime,
            fingerprint: "AB12".to_owned(),
            addresses: vec!["ada@example.com".to_owned()],
            names: vec!["CN=Ada".to_owned()],
            secret: true,
            account: Some(AccountId::new(7)),
            created: 1_700_000_000,
            expires: None,
            origin: KeyOrigin::Imported,
        }
    }

    #[test]
    fn every_query_and_response_survives_json() {
        let id = MessageId::new(9);
        let account = AccountId::new(7);
        round_trip(&Query::Accounts);
        round_trip(&Query::ServerSettings { address: address() });
        round_trip(&Query::Mailboxes);
        round_trip(&Query::Messages {
            scope: MessageScope::Role(MailboxRole::Inbox),
            before: Some(id),
            limit: 50,
        });
        round_trip(&Query::Threads {
            scope: MessageScope::Mailbox(MailboxId::new(3)),
            before: Some(ThreadId::new(4)),
            limit: 50,
        });
        round_trip(&Query::Thread {
            id: ThreadId::new(4),
        });
        round_trip(&Query::MessageBody { id });
        round_trip(&Query::MessageSource { id });
        round_trip(&Query::Attachment {
            message: id,
            part: PartId("1.2".to_owned()),
        });
        round_trip(&Query::Search(Search {
            scope: SearchScope::Account(account),
            criteria: SearchCriteria {
                text: Some("invoice".to_owned()),
                since: Some(1_700_000_000),
                unread: Some(true),
                ..SearchCriteria::default()
            },
            remote: true,
            limit: 100,
        }));
        round_trip(&Query::SyncStates);
        round_trip(&Query::Identities);
        round_trip(&Query::Outbox);
        round_trip(&Query::Keys);
        round_trip(&Query::ExportKey { id: KeyId::new(1) });
        round_trip(&Query::SieveScripts { account });
        round_trip(&Query::Quota { account });

        round_trip(&Response::Accounts(vec![stored_account()]));
        round_trip(&Response::ServerSettings(Some(settings())));
        round_trip(&Response::ServerSettings(Some(ServerSettings::Graph)));
        round_trip(&Response::ServerSettings(Some(ServerSettings::Gmail)));
        round_trip(&Response::ServerSettings(Some(ServerSettings::Jmap(
            JmapSettings {
                session_url: "https://api.fastmail.com/jmap/session".to_owned(),
                username: "ada@example.com".to_owned(),
                auth: Auth::Token,
            },
        ))));
        round_trip(&Response::ServerSettings(Some(ServerSettings::Pop3(
            Pop3Settings {
                incoming: endpoint("pop.example.com", 995, Security::Tls),
                outgoing: endpoint("smtp.example.com", 465, Security::Tls),
                username: "ada".to_owned(),
                auth: Auth::OAuth2(OAuthProvider::Google),
                leave_on_server: true,
            },
        ))));
        round_trip(&Response::Mailboxes(vec![mailbox()]));
        round_trip(&Response::Messages(vec![summary()]));
        round_trip(&Response::Threads(vec![ThreadSummary {
            id: ThreadId::new(4),
            latest: summary(),
            count: 3,
            unread: 1,
            flagged: false,
        }]));
        round_trip(&Response::Thread(vec![summary()]));
        round_trip(&Response::MessageBody(MessageBody {
            id,
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: Vec::new(),
            text: Some("Hello".to_owned()),
            html: None,
            attachments: vec![Attachment {
                part: PartId("2".to_owned()),
                name: Some("a.pdf".to_owned()),
                mime_type: "application/pdf".to_owned(),
                size: 10,
                content_id: None,
                inline: false,
            }],
            security: Some(MessageSecurity {
                scheme: CryptoScheme::OpenPgp,
                encrypted: true,
                decrypted: true,
                signature: Some(Signature {
                    status: SignatureStatus::Valid,
                    signer: Some("Bob <bob@example.org>".to_owned()),
                    fingerprint: Some("CAFE".to_owned()),
                }),
            }),
            receipt_to: Some(person("bob@example.org")),
            unsubscribe: Some(Unsubscribe {
                one_click: true,
                url: Some("https://list.example.org/u/1".to_owned()),
                mailto: None,
            }),
        }));
        round_trip(&Response::MessageSource(MessageSource {
            id,
            raw: Bytes(b"Subject: x\r\n\r\nbody".to_vec()),
        }));
        round_trip(&Response::Attachment(Bytes(vec![1, 2, 3])));
        round_trip(&Response::Search(vec![summary()]));
        round_trip(&Response::SyncStates(vec![AccountSync {
            account,
            state: SyncState::Failed(Failure::new(FailureKind::Unauthenticated, "refused")),
        }]));
        round_trip(&Response::Identities(vec![identity()]));
        round_trip(&Response::Outbox(vec![outbox_item()]));
        round_trip(&Response::Keys(vec![key()]));
        round_trip(&Response::ExportKey("-----BEGIN PGP".to_owned()));
        round_trip(&Response::SieveScripts(vec![SieveScript {
            name: "main".to_owned(),
            active: true,
            content: "keep;".to_owned(),
        }]));
        round_trip(&Response::Quota(vec![Quota {
            root: String::new(),
            resource: QuotaResource::Storage,
            used: 1,
            limit: 2,
        }]));
    }

    #[test]
    fn every_command_and_event_survives_json() {
        let id = MessageId::new(9);
        let account = AccountId::new(7);
        let mailbox_id = MailboxId::new(3);
        let commands = [
            Command::AddAccount(NewAccount {
                display_name: "Ada".to_owned(),
                address: address(),
            }),
            Command::ConfigureAccount {
                id: account,
                settings: settings(),
                secret: Some("secret".to_owned()),
            },
            Command::ConfigureAccount {
                id: account,
                settings: ServerSettings::Gmail,
                secret: None,
            },
            Command::RemoveAccount { id: account },
            Command::Authorize {
                account,
                provider: OAuthProvider::Microsoft,
            },
            Command::CompleteAuthorization {
                account,
                redirect_url: "http://127.0.0.1:5000/?code=x&state=y".to_owned(),
            },
            Command::Sync { account: None },
            Command::FetchOlder {
                mailbox: mailbox_id,
                count: 100,
            },
            Command::SetFlags {
                messages: vec![id],
                change: FlagChange {
                    seen: Some(true),
                    add_keywords: vec!["$label1".to_owned()],
                    ..FlagChange::default()
                },
            },
            Command::MoveMessages {
                messages: vec![id],
                to: mailbox_id,
            },
            Command::CopyMessages {
                messages: vec![id],
                to: mailbox_id,
            },
            Command::DeleteMessages {
                messages: vec![id],
                permanently: false,
            },
            Command::MarkJunk {
                messages: vec![id],
                junk: true,
            },
            Command::CreateMailbox {
                account,
                parent: Some(mailbox_id),
                name: "Receipts".to_owned(),
            },
            Command::RenameMailbox {
                id: mailbox_id,
                parent: None,
                name: "Old".to_owned(),
            },
            Command::DeleteMailbox { id: mailbox_id },
            Command::EmptyMailbox { id: mailbox_id },
            Command::SetSubscribed {
                id: mailbox_id,
                subscribed: false,
            },
            Command::AddIdentity {
                account,
                fields: fields(),
            },
            Command::UpdateIdentity {
                id: IdentityId::new(2),
                fields: fields(),
            },
            Command::RemoveIdentity {
                id: IdentityId::new(2),
            },
            Command::SendMessage {
                draft: draft(),
                replaces: Some(id),
            },
            Command::SendWithUndo {
                draft: draft(),
                replaces: Some(id),
                seconds: 10,
            },
            Command::SaveDraft {
                draft: draft(),
                replaces: None,
            },
            Command::CancelOutgoing {
                id: OutboxId::new(5),
            },
            Command::RetryOutgoing {
                id: OutboxId::new(5),
            },
            Command::SendReceipt { message: id },
            Command::Unsubscribe { message: id },
            Command::ImportKey(KeyImport {
                account: Some(account),
                data: Bytes(vec![1, 2]),
                passphrase: Some("pw".to_owned()),
            }),
            Command::GenerateKey { account },
            Command::RemoveKey { id: KeyId::new(1) },
            Command::PutSieveScript {
                account,
                script: SieveScript {
                    name: "main".to_owned(),
                    active: true,
                    content: "keep;".to_owned(),
                },
            },
            Command::DeleteSieveScript {
                account,
                name: "main".to_owned(),
            },
            Command::ActivateSieveScript {
                account,
                name: None,
            },
        ];
        for command in &commands {
            round_trip(command);
        }

        let events = [
            Event::AccountAdded(stored_account()),
            Event::AccountUpdated(stored_account()),
            Event::AccountRemoved { id: account },
            Event::MailboxesChanged {
                account,
                mailboxes: vec![mailbox()],
            },
            Event::MessagesUpserted(vec![summary()]),
            Event::MessagesRemoved { ids: vec![id] },
            Event::sync_state(account, SyncState::Syncing),
            Event::IdentitiesChanged {
                account,
                identities: vec![identity()],
            },
            Event::OutboxChanged(vec![outbox_item()]),
            Event::MessageSent {
                id: OutboxId::new(5),
                account,
            },
            Event::OutgoingCanceled {
                id: OutboxId::new(5),
                account,
            },
            Event::DraftSaved {
                id: OutboxId::new(5),
                compose: ComposeId(11),
                message: id,
            },
            Event::KeysChanged(vec![key()]),
            Event::AuthorizationRequested {
                account,
                provider: OAuthProvider::Google,
                url: "https://accounts.google.com/o/oauth2/v2/auth?x".to_owned(),
            },
            Event::AuthorizationCompleted {
                account,
                provider: OAuthProvider::Google,
            },
            Event::AuthorizationFailed {
                account,
                failure: Failure::new(FailureKind::Unauthenticated, "denied"),
            },
            Event::SieveScriptsChanged {
                account,
                scripts: Vec::new(),
            },
        ];
        for event in &events {
            round_trip(event);
        }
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
        let json = serde_json::to_value(ServerSettings::Graph).unwrap();
        assert_eq!(json, serde_json::json!({ "protocol": "graph" }));
        let json = serde_json::json!({ "protocol": "gmail" });
        let gmail: ServerSettings = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(gmail, ServerSettings::Gmail);
        assert_eq!(serde_json::to_value(&gmail).unwrap(), json);
        assert_eq!(gmail.auth(), Auth::OAuth2(OAuthProvider::Google));
        assert_eq!(gmail.username(), None);
        assert_eq!(gmail.smtp(), None);
    }
}
