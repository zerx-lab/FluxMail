use serde::{Deserialize, Serialize};

use crate::{
    Account, AccountId, AccountSync, AclEntry, AclRights, AutocryptPreference, Bytes,
    CardDavSettings, CertificateInfo, Contact, ContactFields, ContactId, CustomOAuth, Directory,
    DirectoryEntry, DirectoryId, DiscoveredKey, DkimKeyConfig, DkimKeySource, Draft, EmailAddress,
    EncryptionRecommendation, Endpoint, Failure, FlagChange, Identity, IdentityFields, IdentityId,
    InvitationResponse, JunkFilter, KeyGeneration, KeyId, KeyImport, KeyInfo, Mailbox, MailboxId,
    MessageAuthentication, MessageBody, MessageFormat, MessageId, MessageScope, MessageSource,
    MessageSummary, NetworkSettings, NewAccount, NewDirectory, NewProxy, NewProxyRoute,
    OAuthProvider, OperationId, OutboxId, OutboxItem, PartId, PendingOperation, ProxyMode, Quota,
    ReceiptPolicy, Report, RevocationPolicy, Rule, RuleSet, Search, SearchResult, SecretKeyExport,
    SenderLogo, ServerProtocol, ServerSettings, SieveScript, SmimeTrust, SubmissionCapabilities,
    SyncState, ThreadId, ThreadSummary, UnsubscribeMethod, Vacation,
};

/// A read. The engine answers each with exactly one [`Response`] variant:
/// the one named like the query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Query {
    /// Every account, in the order they were added.
    Accounts,
    /// The servers an address most likely uses, best first: a known
    /// provider's, else what the domain publishes (Mozilla autoconfig, DNS
    /// SRV, Exchange and Microsoft autodiscover, JMAP well-known). Several
    /// entries mean the address can be set up in more than one way (Microsoft
    /// 365: Graph, then IMAP); the client tries them in order. Empty when
    /// nothing is known; the person enters the servers instead.
    ServerSettings { address: EmailAddress },
    /// The proxy, the certificate authorities and the certificate pins every
    /// connection uses.
    NetworkSettings,
    /// The certificates the server at `endpoint` presents, its own first,
    /// without trusting them: connects (upgrading to TLS as `protocol`
    /// does, when the endpoint says STARTTLS) and reads the chain, so a
    /// person can look at it and pin it.
    ServerCertificate {
        protocol: ServerProtocol,
        endpoint: Endpoint,
    },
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
    /// How the message's list can be left, as [`Command::Unsubscribe`] would
    /// act on it now. Reads the source and, for a one-click offer, checks the
    /// message's DKIM signature (which asks DNS).
    UnsubscribeMethod { message: MessageId },
    /// The raw sources of `messages`, in the order given, as one file:
    /// [`MessageFormat::Mbox`] holds them all, [`MessageFormat::Eml`]
    /// exactly one message (more are refused with
    /// [`FailureKind::InvalidInput`](crate::FailureKind)). Fetched from the
    /// servers the first time, like [`Query::MessageSource`].
    ExportMessages {
        messages: Vec<MessageId>,
        format: MessageFormat,
    },
    /// A message's content, fetched from the server the first time.
    MessageBody { id: MessageId },
    /// A message's raw source, fetched from the server the first time.
    MessageSource { id: MessageId },
    /// How a message authenticates: its DKIM signatures, ARC chain, what
    /// the account's own server reports and the DMARC verdict. Computed on
    /// demand from the source and DNS.
    MessageAuthentication { id: MessageId },
    /// The brand logo (BIMI) the message's author domain earned, if any.
    SenderLogo { message: MessageId },
    /// The identity's DKIM signing setup, with the DNS record that
    /// publishes its key; `None` when the identity does not sign.
    DkimKey { identity: IdentityId },
    /// One part of a message, decoded (an attachment, an inline image),
    /// fetched from the server the first time. With `range`, only the
    /// decoded bytes at `(offset, length)` of the part: an IMAP server is
    /// asked for just those (`BINARY.PEEK[part]<offset.length>`), and a
    /// range beyond the part's end answers the bytes that exist, none at
    /// all when `offset` is past it. Requests that leave `range` out get
    /// the whole part.
    Attachment {
        message: MessageId,
        part: PartId,
        #[serde(default)]
        range: Option<(u64, u64)>,
    },
    /// Messages matching a search, newest first, with what asking the
    /// servers came to.
    Search(Search),
    /// An account's local junk filter: whether it is on and how much it has
    /// learned.
    JunkFilter { account: AccountId },
    /// Where every account's synchronization stands.
    SyncStates,
    /// Every change made here that its account's server has not accepted
    /// yet, oldest first within each account.
    PendingOperations,
    /// Every account's identities, by account then as added.
    Identities,
    /// Every message waiting to be sent or stored as a draft, oldest first.
    Outbox,
    /// Every key and certificate held.
    Keys,
    /// A key's or certificate's public part: armored OpenPGP or PEM X.509.
    ExportKey { id: KeyId },
    /// A secret key for backup: an armored OpenPGP secret key or a PKCS #12
    /// file, protected by `passphrase`, which must not be empty. A key
    /// stored protected needs [`Command::UnlockKey`] first.
    ExportSecretKey { id: KeyId, passphrase: String },
    /// The PKCS #10 request (PEM) a certificate authority issues the
    /// certificate for, from an S/MIME key pair [generated
    /// here](Command::GenerateKey). Needs the key unlocked when protected.
    CertificateRequest { id: KeyId },
    /// The account's Sieve scripts, read from its ManageSieve server.
    SieveScripts { account: AccountId },
    /// The account's filter rules and who runs them: the server's own, a
    /// Sieve script FluxMail keeps for the account, or nobody yet. Reads
    /// the server (and, for folders, what is stored here).
    Rules { account: AccountId },
    /// The account's automatic reply, as its server (or its Sieve script)
    /// has it. Refused with [`FailureKind::Unsupported`](crate::FailureKind)
    /// when nothing can send one for the account.
    Vacation { account: AccountId },
    /// The account's quotas, read from its server.
    Quota { account: AccountId },
    /// What the read receipt (MDN, RFC 8098) a message carries says, as a
    /// [`Report`] of kind [`ReportKind::Receipt`](crate::ReportKind::Receipt);
    /// `None` when the message is not a receipt. The engine reads it from
    /// the stored message for every account; a JMAP server's own `MDN/parse`
    /// (RFC 9007) only adds what the text does not show.
    ReceiptReport { message: MessageId },
    /// What sending through the account accepts: DSN, REQUIRETLS, delayed
    /// release, priority, its size and recipient limits. SMTP accounts
    /// answer from what the server announced the last time the engine
    /// connected to it, and connect once to ask when there is none yet.
    SubmissionCapabilities { account: AccountId },
    /// What the account does with read receipts it is asked for.
    ReceiptPolicy { account: AccountId },
    /// Who may do what in a mailbox of an IMAP account (ACL, RFC 4314), as
    /// its server lists it. Refused with
    /// [`FailureKind::Unsupported`](crate::FailureKind) for an account
    /// whose protocol has no access lists or whose server lacks ACL, and
    /// with [`FailureKind::PermissionDenied`](crate::FailureKind) when the
    /// account may not read the list.
    MailboxAcl {
        account: AccountId,
        mailbox: MailboxId,
    },
    /// What the server lets `identifier` have in a mailbox (`LISTRIGHTS`):
    /// the rights it always has and the groups of rights that can change.
    /// Refused like [`Query::MailboxAcl`].
    MailboxAclRights {
        account: AccountId,
        mailbox: MailboxId,
        identifier: String,
    },
    /// The certificate authorities the person added for S/MIME and the
    /// certificates they trust for one address each.
    SmimeTrust,
    /// Every LDAP directory searched for correspondents and their S/MIME
    /// certificates, in the order they were added.
    Directories,
    /// People whose name or address contains `query`, from every directory
    /// that answers. Empty when none is configured or none finds anyone.
    DirectorySearch { query: String },
    /// OpenPGP keys published for an address: Web Key Directory (the
    /// advanced, then the direct method), then the keys.openpgp.org
    /// keyserver. Reads the network; nothing is imported. Only keys with a
    /// user id for the address are found.
    DiscoverKeys { address: EmailAddress },
    /// What an account tells correspondents about encrypting to it.
    AutocryptPreference { account: AccountId },
    /// Whether a message from `account` to `recipients` should be
    /// encrypted, by Autocrypt's recommendation algorithm: from what the
    /// account learned of each recipient's key and how fresh it is, and
    /// from the account's own preference. `reply_to` is the message being
    /// answered: an answer to an encrypted message is encrypted by default.
    EncryptionRecommendation {
        account: AccountId,
        recipients: Vec<EmailAddress>,
        #[serde(default)]
        reply_to: Option<MessageId>,
    },
    /// A fresh Autocrypt Setup Code: 36 digits in nine blocks of four, made
    /// from the system's random numbers. Show it to the person before
    /// [`Command::SendAutocryptSetupMessage`] uses it; the engine does not
    /// keep it.
    AutocryptSetupCode,
    /// What the OAuth 2.0 authorization server at `issuer` (an `https`
    /// address, or a bare host name) says about itself, read from its
    /// metadata document (RFC 8414, else OpenID Connect Discovery) and
    /// checked: the document names the issuer it was asked under, every
    /// endpoint is `https`, and the server supports PKCE `S256`. The answer
    /// has no client registration (`client_id` is empty): the person
    /// registers the app at the server and adds it. Reaches the network.
    DiscoverOAuth { issuer: String },
    /// The contacts that match `search`, best match first, for address
    /// autocomplete and the address book list. A word of `search` matches
    /// the start of the contact's name, of a word in it, or of an address
    /// (and of the parts of one, split at `.`, `-`, `_` and `@`); every word
    /// must match. A contact the person saved ranks before one the engine
    /// collected; each group ranks by how often and how recently the person
    /// wrote to the contact. An empty `search` lists the whole address book
    /// in that order. At most `limit` contacts, and never more than
    /// `MAX_PAGE_SIZE` of the engine; 0 asks for that many.
    Contacts { search: String, limit: u32 },
    /// One contact. Refused with
    /// [`FailureKind::NotFound`](crate::FailureKind) when there is none.
    Contact { id: ContactId },
    /// The contacts as one vCard 4.0 file (RFC 6350), in the order of `ids`;
    /// an id that does not exist is refused. An empty `ids` exports every
    /// contact the person saved (not the collected ones).
    ExportVcard { ids: Vec<ContactId> },
    /// The CardDAV server of an account; `None` when it has none.
    CardDav { account: AccountId },
}

/// The answer to a [`Query`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Response {
    Accounts(Vec<Account>),
    ServerSettings(Vec<ServerSettings>),
    NetworkSettings(NetworkSettings),
    ServerCertificate(Vec<CertificateInfo>),
    Mailboxes(Vec<Mailbox>),
    Messages(Vec<MessageSummary>),
    Threads(Vec<ThreadSummary>),
    Thread(Vec<MessageSummary>),
    UnsubscribeMethod(UnsubscribeMethod),
    ExportMessages(Bytes),
    MessageBody(MessageBody),
    MessageSource(MessageSource),
    MessageAuthentication(MessageAuthentication),
    SenderLogo(Option<SenderLogo>),
    DkimKey(Option<DkimKeyConfig>),
    Attachment(Bytes),
    Search(SearchResult),
    JunkFilter(JunkFilter),
    SyncStates(Vec<AccountSync>),
    PendingOperations(Vec<PendingOperation>),
    Identities(Vec<Identity>),
    Outbox(Vec<OutboxItem>),
    Keys(Vec<KeyInfo>),
    ExportKey(String),
    ExportSecretKey(SecretKeyExport),
    CertificateRequest(String),
    SieveScripts(Vec<SieveScript>),
    Rules(RuleSet),
    Vacation(Vacation),
    Quota(Vec<Quota>),
    ReceiptReport(Option<Report>),
    SubmissionCapabilities(SubmissionCapabilities),
    ReceiptPolicy(ReceiptPolicy),
    MailboxAcl(Vec<AclEntry>),
    MailboxAclRights(AclRights),
    SmimeTrust(SmimeTrust),
    Directories(Vec<Directory>),
    DirectorySearch(Vec<DirectoryEntry>),
    DiscoveredKeys(Vec<DiscoveredKey>),
    AutocryptPreference(AutocryptPreference),
    EncryptionRecommendation(EncryptionRecommendation),
    AutocryptSetupCode(String),
    DiscoverOAuth(CustomOAuth),
    Contacts(Vec<Contact>),
    Contact(Contact),
    ExportVcard(Bytes),
    CardDav(Option<CardDavSettings>),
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
    /// Changes the account's display name, validated like the one of
    /// [`Command::AddAccount`]; the address stays. Answered with
    /// [`Event::AccountUpdated`].
    UpdateAccount {
        id: AccountId,
        display_name: String,
    },
    /// Gives up a queued change that failed (its server keeps refusing it
    /// or the engine cannot send it): the account's worker drops it and
    /// puts back what the change did here, as it does for a change the
    /// server refuses, the next time it replays the queue (which needs a
    /// connection to the server). A change that has not failed yet is
    /// refused with [`FailureKind::Conflict`](crate::FailureKind), one that
    /// is not queued (any more) with [`FailureKind::NotFound`](crate::FailureKind).
    /// See [`PendingOperation`].
    DiscardOperation {
        id: OperationId,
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
    /// Starts signing the account in with an OAuth 2.0 provider through the
    /// device authorization grant (RFC 8628), for a person who cannot or does
    /// not want to be redirected back to this app: the engine answers with
    /// [`Event::DeviceCodeIssued`], whose code the client shows next to the
    /// address to visit on any other device, and polls the provider until the
    /// person approves. It ends in [`Event::AuthorizationCompleted`] or
    /// [`Event::AuthorizationFailed`]; a provider without the grant fails with
    /// [`FailureKind::Unsupported`](crate::FailureKind::Unsupported).
    AuthorizeWithDeviceCode {
        account: AccountId,
        provider: OAuthProvider,
    },
    /// Syncs one account now, or every configured account.
    Sync {
        account: Option<AccountId>,
    },
    /// Routes every connection through `proxy`, or directly with `None`.
    /// Takes effect for connections opened from now on; answers with
    /// [`Event::NetworkSettingsChanged`].
    SetProxy {
        proxy: Option<NewProxy>,
    },
    /// Trusts the certificate authorities in `pem` (one or several
    /// certificates, PEM) for every server they sign for, on top of the
    /// Mozilla roots and the system's. Answers with
    /// [`Event::NetworkSettingsChanged`].
    AddTrustedCertificate {
        pem: String,
    },
    /// Stops trusting the authority with this SHA-256 (hex, any case).
    RemoveTrustedCertificate {
        sha256: String,
    },
    /// Trusts exactly the certificate with this SHA-256 (hex, any case) for
    /// `host:port`, alongside the pins already there, so that a certificate
    /// can be replaced without a gap. How a server with a self-signed
    /// certificate is accepted.
    PinCertificate {
        host: String,
        port: u16,
        sha256: String,
    },
    /// Removes every pin of `host:port`; [`Command::RemovePin`] removes one.
    UnpinCertificate {
        host: String,
        port: u16,
    },
    /// Downloads up to `count` messages older than the oldest stored one of
    /// the mailbox.
    FetchOlder {
        mailbox: MailboxId,
        count: u32,
    },
    /// Downloads the members of a conversation that this device does not
    /// hold yet (replies the sync window never listed, older mail), asking
    /// the account's server. They are stored as ordinary messages of their
    /// folders. A server that cannot list a conversation refuses.
    FetchThread {
        thread: ThreadId,
    },
    /// Changes flags and keywords here at once and on the server at the
    /// next sync.
    SetFlags {
        messages: Vec<MessageId>,
        change: FlagChange,
    },
    /// Moves messages to another folder, of their account or of another
    /// one. Into another account's folder a message goes as a copy that
    /// keeps its flags; its original is deleted once that account's server
    /// holds the copy (one the server refuses stays where it was).
    MoveMessages {
        messages: Vec<MessageId>,
        to: MailboxId,
    },
    /// Copies messages to another folder, of their account or of another
    /// one, with their flags.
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
    /// Switches an account's local junk filter on or off, and answers with
    /// [`Event::JunkFilterChanged`] when that changed it. The filter learns
    /// from every [`Command::MarkJunk`] whether it is on or not; switched
    /// on, and once it has learned enough of both kinds, it moves arriving
    /// inbox mail that it scores as junk to the account's junk folder, as
    /// `MarkJunk` does, unless the server flagged the message `$Junk` or
    /// `$NotJunk` already. It judges by the message's subject, sender and
    /// the body when it was downloaded already, and downloads nothing for it.
    SetJunkFilter {
        account: AccountId,
        enabled: bool,
    },
    /// Hides messages from the lists of their folder and of every role
    /// scope (the unified inbox) until `until`, seconds since the Unix epoch;
    /// `None` brings them back at once. A time that has passed already ends
    /// the snooze at once. When the time comes the engine marks each message
    /// unread and announces it with [`Event::MessagesUpserted`], then
    /// [`Event::NewMail`]. The snooze is kept on this device only: it
    /// survives restarts, follows a message moved to another folder and is
    /// gone with the message. Conversation and search results keep showing
    /// snoozed messages, with [`MessageSummary::snoozed_until`] set.
    Snooze {
        messages: Vec<MessageId>,
        until: Option<i64>,
    },
    /// Appends the messages of `data` to the folder, with the read, answered,
    /// flagged, draft and forwarded state their `Status`, `X-Status` and
    /// `X-Mozilla-Status` headers carry (a deleted mark is not carried over:
    /// the message is imported). [`MessageFormat::Mbox`] holds any number of
    /// messages (mboxo and mboxrd files are read alike), [`MessageFormat::Eml`]
    /// exactly one. A message over the engine's size limit refuses the whole
    /// import ([`FailureKind::InvalidInput`](crate::FailureKind)) before any
    /// of it is stored. Messages of a POP3 account are stored here at once;
    /// those of every other account are queued durably, in batches, and
    /// reach the server the next time the account syncs (see
    /// [`OperationKind::ImportMessages`](crate::OperationKind)).
    ImportMessages {
        mailbox: MailboxId,
        format: MessageFormat,
        data: Bytes,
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
    /// Deletes a folder. On a Gmail account a folder is a label: only the
    /// label goes, and its messages stay in All Mail and in any other label.
    /// On every other account the folder's messages are deleted with it (a
    /// JMAP message also filed in another folder stays there).
    DeleteMailbox {
        id: MailboxId,
    },
    /// Deletes every message of a folder for good (emptying the trash).
    EmptyMailbox {
        id: MailboxId,
    },
    /// Marks every message of a folder read: here at once (one storage
    /// update), and on the server as one queued operation, so it also
    /// reaches messages never downloaded here and survives being offline.
    /// Mail that reached the server after this command was issued stays
    /// unread.
    MarkMailboxRead {
        mailbox: MailboxId,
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
    /// Queues a send for the Unix time `at`. Until then the message waits
    /// in the outbox, where [`Command::CancelOutgoing`] takes it back, also
    /// after a restart; a time that has passed sends it at once. A JMAP
    /// server that can hold a submission that long holds it, so the mail
    /// leaves even when this app is closed, and the hold can still be
    /// canceled. Any other account holds it on this device until `at`.
    ///
    /// `server_hold` lets a server that cannot give the message back hold
    /// it as well (SMTP `FUTURERELEASE`, a Microsoft Graph deferred send)
    /// when `at` is within the server's limit: the mail then leaves even
    /// when this app is closed, but
    /// [`Scheduled::cancelable`](crate::Scheduled::cancelable) is `false`
    /// from the moment the server has it and the send cannot be stopped.
    SendLater {
        draft: Draft,
        replaces: Option<MessageId>,
        at: i64,
        #[serde(default)]
        server_hold: bool,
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
    /// Answers the invitation `message` holds: queues an iTIP `REPLY` (RFC
    /// 5546) to its organizer from the account address the event invites.
    /// Refused when the message holds no invitation, the event is
    /// withdrawn or a later version is known, or none of the account's
    /// addresses is among the attendees.
    RespondToInvitation {
        account: AccountId,
        message: MessageId,
        response: InvitationResponse,
        /// A note the organizer reads with the answer.
        comment: Option<String>,
    },
    /// Leaves the mailing list a message came from: a one-click POST (RFC
    /// 8058) or a mail to its `mailto:` address.
    Unsubscribe {
        message: MessageId,
    },
    /// Makes the identity sign its outgoing mail with DKIM, replacing an
    /// earlier key. `domain` is the signing domain (`d=`): the address's
    /// domain or a parent of it. The key's DNS record is read back with
    /// [`Query::DkimKey`].
    SetDkimKey {
        identity: IdentityId,
        domain: String,
        selector: String,
        source: DkimKeySource,
    },
    /// Stops the identity signing and forgets its key.
    RemoveDkimKey {
        identity: IdentityId,
    },
    ImportKey(KeyImport),
    /// Generates a key for an identity of the account: an OpenPGP key, or an
    /// S/MIME key pair that waits for its certificate.
    GenerateKey {
        account: AccountId,
        #[serde(default)]
        options: KeyGeneration,
    },
    RemoveKey {
        id: KeyId,
    },
    /// Opens a key stored protected by a passphrase, until [`Command::LockKey`]
    /// or the engine stops.
    UnlockKey {
        id: KeyId,
        passphrase: String,
    },
    LockKey {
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
    /// Renames a Sieve script on the account's ManageSieve server; it stays
    /// active if it was. Answered with [`Event::SieveScriptsChanged`].
    RenameSieveScript {
        account: AccountId,
        from: String,
        to: String,
    },
    /// Replaces the account's filter rules with `rules`, in order. Folders
    /// are the account's own mailboxes. A rule the account's host cannot
    /// express (a Sieve server without the extension it needs) refuses the
    /// whole command with [`FailureKind::Unsupported`](crate::FailureKind),
    /// and so does an account whose rules [`RuleSet::editable`] says are
    /// not FluxMail's to change; nothing changes then. Answered with
    /// [`Event::RulesChanged`].
    SetRules {
        account: AccountId,
        rules: Vec<Rule>,
    },
    /// Sets the account's automatic reply, refused like
    /// [`Command::SetRules`] when the host cannot express it. Answered with
    /// [`Event::VacationChanged`].
    SetVacation {
        account: AccountId,
        vacation: Vacation,
    },
    SetMailboxColor {
        mailbox: MailboxId,
        color: Option<crate::MailboxColor>,
    },
    /// Sends the account's read receipt (MDN, RFC 8098) for a message, with
    /// `kind` as the disposition: [`Displayed`](crate::ReceiptKind::Displayed)
    /// is [`Command::SendReceipt`]; `Deleted` says it was deleted unread;
    /// `Denied` refuses the request; `Dispatched`, `Processed` and `Failed`
    /// report what became of it. The message must have asked for a receipt
    /// and none may have been queued or sent for it yet. Refused when the
    /// account's [`ReceiptPolicy`] is `Never`.
    SendDisposition {
        message: MessageId,
        kind: crate::ReceiptKind,
    },
    /// Sets what the account does with read receipts it is asked for.
    /// Answered with [`Event::ReceiptPolicyChanged`].
    SetReceiptPolicy {
        account: AccountId,
        policy: ReceiptPolicy,
    },
    /// Chooses where the global proxy comes from: the one set with
    /// [`Command::SetProxy`] or the environment's. Answers with
    /// [`Event::NetworkSettingsChanged`].
    SetProxyMode {
        mode: ProxyMode,
    },
    /// Sets the destinations that skip every proxy: host names
    /// (`mail.example.com`), domains with their subdomains (`.example.com`)
    /// and networks (`10.0.0.0/8`). A rule that cannot be read refuses the
    /// whole list. Answers with [`Event::NetworkSettingsChanged`].
    SetProxyBypass {
        rules: Vec<String>,
    },
    /// Routes one account's connections its own way, or lets them follow the
    /// global proxy again with `None`. Answers with
    /// [`Event::NetworkSettingsChanged`].
    SetAccountProxy {
        account: AccountId,
        route: Option<NewProxyRoute>,
    },
    /// Chooses whether servers' certificates are looked up for revocation.
    /// Answers with [`Event::NetworkSettingsChanged`].
    SetRevocationPolicy {
        policy: RevocationPolicy,
    },
    /// Trusts the public key of the certificate with this SHA-256 of its
    /// `SubjectPublicKeyInfo` (hex, any case) for `host:port`, alongside
    /// the pins already there: a renewed certificate with the same key is
    /// still accepted.
    PinPublicKey {
        host: String,
        port: u16,
        sha256: String,
    },
    /// Removes the one pin of `host:port` with this SHA-256 (hex, any case;
    /// certificate or key), leaving the others.
    RemovePin {
        host: String,
        port: u16,
        sha256: String,
    },
    /// Gives `identifier` the rights `rights` (RFC 4314 letters) in a
    /// mailbox of an IMAP account, replacing what it had; a leading `+` or
    /// `-` adds or removes just those rights, a leading `-` on the
    /// identifier makes the entry a negative one. Needs the server's ACL
    /// and the right to administer the mailbox; refused like
    /// [`Query::MailboxAcl`]. The server changes it at once; nothing is
    /// queued, so the account must be reachable.
    SetMailboxAcl {
        account: AccountId,
        mailbox: MailboxId,
        identifier: String,
        rights: String,
    },
    /// Removes the entry of `identifier` from a mailbox's access list,
    /// refused like [`Command::SetMailboxAcl`].
    DeleteMailboxAcl {
        account: AccountId,
        mailbox: MailboxId,
        identifier: String,
    },
    /// Trusts a certificate authority for S/MIME, from its PEM or DER
    /// certificate(s): signatures whose signer's certificate chains to it
    /// are valid. Each must be a CA certificate.
    AddSmimeAuthority {
        pem: String,
    },
    /// Stops trusting the S/MIME authority with this SHA-256 (uppercase hex).
    RemoveSmimeAuthority {
        sha256: String,
    },
    /// Trusts the certificate with this SHA-256 fingerprint for signatures
    /// from `address`, whatever issued it: how a person accepts a
    /// correspondent whose certificate no authority vouches for.
    TrustSmimeCertificate {
        fingerprint: String,
        address: String,
    },
    /// Takes back [`Command::TrustSmimeCertificate`].
    UntrustSmimeCertificate {
        fingerprint: String,
        address: String,
    },
    /// Keeps an LDAP directory, with its bind password in the secret store.
    AddDirectory(NewDirectory),
    RemoveDirectory {
        id: DirectoryId,
    },
    /// Looks `address` up in the directories for S/MIME certificates and
    /// keeps the ones it finds as keys, so mail to it can be encrypted.
    DiscoverCertificate {
        address: String,
    },
    /// Imports the key a lookup found for `address` ([`Query::DiscoverKeys`]
    /// lists them): looks the address up again and keeps the key with
    /// `fingerprint`, as an unverified correspondent's key. Answered with
    /// [`Event::KeysChanged`]. Refused when the lookup no longer finds it.
    ImportDiscoveredKey {
        address: EmailAddress,
        fingerprint: String,
    },
    /// Records that the person confirmed (or no longer confirms) that the
    /// key with `fingerprint` belongs to the owner its addresses name.
    /// Messages signed by a verified key read [`SignatureStatus::Valid`]
    /// (crate::SignatureStatus); by a key the engine learned by itself and
    /// the person never verified, [`SignatureStatus::Unverified`]
    /// (crate::SignatureStatus). Answered with [`Event::KeysChanged`].
    SetKeyVerified {
        fingerprint: String,
        verified: bool,
    },
    /// Sets the `prefer-encrypt` attribute the account's `Autocrypt` header
    /// carries.
    SetAutocryptPreference {
        account: AccountId,
        preference: AutocryptPreference,
    },
    /// Makes an Autocrypt Setup Message (Autocrypt Level 1) of the account's
    /// OpenPGP secret key, encrypted with `setup_code` (from
    /// [`Query::AutocryptSetupCode`]), and sends it to the account's own
    /// address through the outbox. Another device imports it with
    /// [`Command::ImportAutocryptSetupMessage`]. Needs the key unlocked when
    /// protected.
    SendAutocryptSetupMessage {
        account: AccountId,
        setup_code: String,
    },
    /// Opens the Autocrypt Setup Message `message` with `setup_code` and
    /// keeps the secret key it carries for the message's account. Answered
    /// with [`Event::KeysChanged`]. A wrong code is
    /// [`FailureKind::InvalidInput`](crate::FailureKind).
    ImportAutocryptSetupMessage {
        message: MessageId,
        setup_code: String,
    },
    /// Adds a contact. With `account`, the contact is created in that
    /// account's first CardDAV address book at the next sync of its
    /// contacts; the account must have a CardDAV server. At least one
    /// address or a name is needed. Answered with
    /// [`Event::ContactsChanged`].
    AddContact {
        fields: ContactFields,
        #[serde(default)]
        account: Option<AccountId>,
    },
    /// Replaces a contact's fields, and saves it if it was collected. A
    /// synced contact is uploaded at the next sync of its contacts.
    /// Answered with [`Event::ContactsChanged`].
    UpdateContact {
        id: ContactId,
        fields: ContactFields,
    },
    /// Removes a contact. A synced contact is removed from its server at
    /// the next sync of its contacts. Answered with
    /// [`Event::ContactsChanged`].
    RemoveContact {
        id: ContactId,
    },
    /// Imports the contacts of vCard text (versions 3.0 and 4.0, one card
    /// or many). A card whose `UID` matches a contact held here replaces
    /// that contact. Answered with [`Event::ContactsChanged`]; a text that
    /// holds no card is refused with
    /// [`FailureKind::InvalidInput`](crate::FailureKind).
    ImportVcard {
        data: Bytes,
    },
    /// Keeps the account's CardDAV server, or forgets it with `None` (the
    /// contacts synced from it go too). `password` is kept in the secret
    /// store as the server's own password; `None` keeps the one held, and an
    /// account without one signs in with its mail credentials. Answered with
    /// [`Event::CardDavChanged`]; the first sync follows with the account's
    /// next round, or [`Command::SyncContacts`].
    SetCardDav {
        account: AccountId,
        settings: Option<CardDavSettings>,
        #[serde(default)]
        password: Option<String>,
    },
    /// Syncs the account's CardDAV address books now: uploads what changed
    /// here, then reads what changed on the server. Blocks on the server.
    /// Answered with [`Event::ContactsChanged`].
    SyncContacts {
        account: AccountId,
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
    /// Messages that newly arrived in an inbox, during a sync or from a push,
    /// or whose [snooze](Command::Snooze) ended. Not sent for the first sync
    /// of a mailbox, for older mail fetched on request, for messages this
    /// client moved, saved or imported itself, or for messages the server
    /// already flags as read. Each message is also announced by
    /// [`Event::MessagesUpserted`], which comes first. A snooze that ends
    /// announces its messages whatever folder they are in.
    NewMail {
        account: AccountId,
        messages: Vec<MessageId>,
    },
    /// An account's junk filter after its switch moved or it learned from
    /// marked messages, replacing what was known of it.
    JunkFilterChanged(JunkFilter),
    /// The account's whole list of queued changes, replacing what was known
    /// of it, after one was queued, sent, refused, failed or given up.
    PendingOperationsChanged {
        account: AccountId,
        operations: Vec<PendingOperation>,
    },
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
    /// The client shows `user_code` and asks the person to enter it at
    /// `verification_uri` on any device; the engine keeps polling until
    /// the person approves or `expires_at` (Unix seconds, UTC) passes.
    DeviceCodeIssued {
        account: AccountId,
        provider: OAuthProvider,
        user_code: String,
        verification_uri: String,
        expires_at: i64,
    },
    /// The account's whole Sieve script list, after a change made here.
    SieveScriptsChanged {
        account: AccountId,
        scripts: Vec<SieveScript>,
    },
    /// The account's rules after a change made here, replacing what was
    /// known. Also sent when a change to its Sieve scripts changed them.
    RulesChanged {
        account: AccountId,
        rules: RuleSet,
    },
    /// The account's automatic reply after a change made here, replacing
    /// what was known. Also sent when a change to its Sieve scripts changed
    /// it.
    VacationChanged {
        account: AccountId,
        vacation: Vacation,
    },
    /// The network settings after a change made here, replacing what was
    /// known.
    NetworkSettingsChanged(NetworkSettings),
    /// Text the account's server says MUST be shown to the person (an IMAP
    /// `[ALERT]` response code, RFC 3501), verbatim and in the order the
    /// server sent it.
    ServerAlert {
        account: AccountId,
        message: String,
    },
    /// The script's `WARNINGS` (RFC 5804), as the ManageSieve server gave
    /// them when it stored or checked `script`: it took the script, but
    /// something in it may not do what was meant. Sent after
    /// [`Event::SieveScriptsChanged`], [`Event::RulesChanged`] or
    /// [`Event::VacationChanged`] for the change that produced them, never
    /// when there are none.
    SieveWarnings {
        account: AccountId,
        script: String,
        warnings: Vec<String>,
    },
    /// The account's receipt policy after a change made here.
    ReceiptPolicyChanged {
        account: AccountId,
        policy: ReceiptPolicy,
    },
    /// The S/MIME authorities and trusted certificates after a change made
    /// here, replacing what was known.
    SmimeTrustChanged(SmimeTrust),
    /// The whole directory list after a change made here, replacing what
    /// was known.
    DirectoriesChanged(Vec<Directory>),
    /// The contacts changed (added, edited, removed, collected, imported or
    /// synced): ask again with [`Query::Contacts`].
    ContactsChanged,
    /// The account's CardDAV server after a change made here.
    CardDavChanged {
        account: AccountId,
        settings: Option<CardDavSettings>,
    },
}

impl Event {
    /// The event that says `account` is now in `state`.
    pub fn sync_state(account: AccountId, state: SyncState) -> Self {
        Self::SyncStateChanged(AccountSync {
            account,
            state,
            retry_at: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ArcResult, Attachment, AttachmentContent, Auth, AuthVerdict, ComposeId, Correspondent,
        CryptoScheme, DeliveryAction, DkimAlgorithm, DkimSignatureResult, DmarcAlignment,
        DmarcPolicy, DmarcPsd, DmarcResult, Endpoint, FailureKind, GmailSettings, GraphSettings,
        ImapSettings, JmapSettings, KeyAlgorithm, KeyOrigin, MailboxRole, MarkCertificate,
        MatchKind, MessageFlags, MessageSecurity, NewAttachment, OperationKind, OutboxKind,
        OutboxState, Pop3Retention, Pop3Settings, ProtectedHeaders, Protection, QuotaResource,
        ReceiptDisposition, ReceiptKind, RemoteSearch, Report, ReportKind, ReportRecipient,
        ReportedAuthentication, ReportedDkim, RuleAction, RuleCondition, RuleHost, SearchCriteria,
        SearchScope, SearchSnippet, SecretKeyFormat, Security, Signature, SignatureStatus,
        SpfCheck, SpfIdentity, SpfReport, SpfVerdict, TextMatch, Unsubscribe,
    };
    use serde::de::DeserializeOwned;

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) {
        let json = serde_json::to_string(value).unwrap();
        let back: T = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, value, "through {json}");
    }

    fn custom_oauth() -> CustomOAuth {
        CustomOAuth {
            issuer: Some("https://id.example.org".to_owned()),
            authorization_endpoint: "https://id.example.org/authorize".to_owned(),
            token_endpoint: "https://id.example.org/token".to_owned(),
            revocation_endpoint: Some("https://id.example.org/revoke".to_owned()),
            device_authorization_endpoint: Some("https://id.example.org/device".to_owned()),
            userinfo_endpoint: None,
            client_id: "client".to_owned(),
            client_secret: Some("secret".to_owned()),
            scopes: vec!["openid".to_owned(), "email".to_owned()],
            sasl: crate::OAuthSasl::OAuthBearer,
            client_auth: crate::OAuthClientAuth::Basic,
        }
    }

    /// A client that has no byte ranges or shared folders yet keeps working.
    #[test]
    fn older_json_without_a_range_or_shared_mailbox_fields_still_reads() {
        let query: Query =
            serde_json::from_str(r#"{"type":"attachment","data":{"message":4,"part":"1.2"}}"#)
                .unwrap();
        assert_eq!(
            query,
            Query::Attachment {
                message: MessageId::new(4),
                part: PartId("1.2".to_owned()),
                range: None,
            }
        );
        let mut json = serde_json::to_value(mailbox()).unwrap();
        let fields = json.as_object_mut().unwrap();
        fields.remove("shared");
        fields.remove("rights");
        let read: Mailbox = serde_json::from_value(json).unwrap();
        assert_eq!(read, mailbox());
    }

    fn rule_set() -> RuleSet {
        RuleSet {
            host: RuleHost::Sieve,
            rules: vec![Rule {
                id: None,
                name: "Invoices".to_owned(),
                enabled: true,
                all: true,
                conditions: vec![
                    RuleCondition::Subject(TextMatch {
                        how: MatchKind::Contains,
                        value: "invoice".to_owned(),
                        negated: false,
                    }),
                    RuleCondition::HasAttachment,
                ],
                actions: vec![
                    RuleAction::MoveTo(MailboxId::new(3)),
                    RuleAction::Forward(address()),
                ],
                stop: true,
            }],
            editable: true,
        }
    }

    fn vacation() -> Vacation {
        Vacation {
            enabled: true,
            subject: Some("Away".to_owned()),
            text: "Back on Monday.".to_owned(),
            html: Some("<p>Back on Monday.</p>".to_owned()),
            from: Some(1_764_547_200),
            until: Some(1_765_152_000),
            days: Some(3),
            identity: Some(crate::IdentityId::new(2)),
        }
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
            size: Some(4_096),
            unread: 2,
            subscribed: true,
            selectable: true,
            color: None,
            shared: false,
            rights: None,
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
            snoozed_until: Some(1_764_633_600),
            focused: Some(true),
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
            signature_html: None,
            is_default: true,
            remote_id: None,
        }
    }

    fn fields() -> IdentityFields {
        IdentityFields {
            name: "Ada L.".to_owned(),
            address: address(),
            reply_to: Some(address()),
            signature: String::new(),
            signature_html: Some("<b>Ada</b>".to_owned()),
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
                inline: true,
            }),
            dsn: Some(crate::DsnRequest {
                notify: crate::DsnNotify::On {
                    success: true,
                    failure: true,
                    delay: false,
                },
                ret: Some(crate::DsnReturn::Headers),
                envelope_id: Some("msg-11".to_owned()),
            }),
            require_tls: true,
            priority: Some(crate::Priority::High),
            sensitivity: Some(crate::Sensitivity::CompanyConfidential),
            reply_to: Some(person("replies@example.org")),
            headers: vec![crate::DraftHeader {
                name: "X-Mailer".to_owned(),
                value: "FluxMail".to_owned(),
            }],
            invitation: Some(new_invitation()),
        }
    }

    fn new_invitation() -> crate::NewInvitation {
        crate::NewInvitation {
            method: crate::InvitationMethod::Request,
            uid: Some("event-1@example.com".to_owned()),
            sequence: 2,
            summary: Some("Planning".to_owned()),
            location: Some("Room 4".to_owned()),
            description: None,
            start: crate::EventTime {
                seconds: 1_765_875_600,
                zone: crate::EventZone::Named("Europe/Berlin".to_owned()),
                all_day: false,
            },
            end: None,
            recurrence: None,
            attendees: vec![crate::Participant {
                address: "bob@example.org".to_owned(),
                name: Some("Bob".to_owned()),
                role: crate::ParticipantRole::Optional,
                status: crate::ParticipationStatus::NeedsAction,
                rsvp: true,
            }],
        }
    }

    fn pending_operation() -> PendingOperation {
        PendingOperation {
            id: OperationId::new(12),
            account: AccountId::new(7),
            kind: OperationKind::MoveMessages,
            messages: vec![MessageId::new(9)],
            mailbox: Some(MailboxId::new(3)),
            attempts: 2,
            failure: Some("the server dropped the connection".to_owned()),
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
            scheduled: Some(crate::Scheduled {
                at: 1_764_547_400,
                on_server: true,
                cancelable: false,
                cancellation_requested: false,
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
            protected: true,
            pending: true,
            verification: crate::KeyVerification::Verified { at: 1_700_000_100 },
        }
    }

    fn authentication() -> MessageAuthentication {
        MessageAuthentication {
            dkim: vec![DkimSignatureResult {
                domain: "example.org".to_owned(),
                selector: "s1".to_owned(),
                identity: Some("@example.org".to_owned()),
                algorithm: "rsa-sha256".to_owned(),
                result: AuthVerdict::Fail,
                reason: Some("body hash did not verify".to_owned()),
                signed_headers: vec!["from".to_owned(), "subject".to_owned()],
                body_length_limited: false,
            }],
            arc: ArcResult {
                result: AuthVerdict::Pass,
                instances: 2,
                failed_instance: None,
                reason: None,
                sealers: vec!["a.example".to_owned(), "b.example".to_owned()],
            },
            reported: vec![ReportedAuthentication {
                authserv_id: "mx.example.com".to_owned(),
                spf: Some(SpfReport {
                    result: SpfVerdict::SoftFail,
                    domain: Some("example.org".to_owned()),
                }),
                dkim: vec![ReportedDkim {
                    result: AuthVerdict::Pass,
                    domain: Some("example.org".to_owned()),
                    selector: Some("s1".to_owned()),
                }],
                dmarc: Some(AuthVerdict::Fail),
            }],
            dmarc: DmarcResult {
                result: AuthVerdict::Pass,
                reason: None,
                from_domain: Some("example.org".to_owned()),
                record_domain: Some("example.org".to_owned()),
                policy: Some(DmarcPolicy::Reject),
                subdomain_policy: Some(DmarcPolicy::Quarantine),
                non_existent_subdomain_policy: Some(DmarcPolicy::Reject),
                psd: DmarcPsd::Organizational,
                testing: true,
                organizational_domain: Some("example.org".to_owned()),
                effective_policy: Some(DmarcPolicy::Quarantine),
                percent: Some(100),
                dkim_alignment: DmarcAlignment::Relaxed,
                spf_alignment: DmarcAlignment::Strict,
                dkim_aligned: true,
                spf_aligned: false,
            },
            spf: Some(SpfCheck {
                result: SpfVerdict::Pass,
                identity: SpfIdentity::MailFrom,
                domain: "example.org".to_owned(),
                client_ip: "2001:db8::1".parse().unwrap(),
                helo: Some("mail.example.org".to_owned()),
                explanation: None,
            }),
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
        round_trip(&Query::UnsubscribeMethod { message: id });
        round_trip(&Query::ExportMessages {
            messages: vec![id],
            format: MessageFormat::Mbox,
        });
        round_trip(&Query::MessageBody { id });
        round_trip(&Query::MessageSource { id });
        round_trip(&Query::MessageAuthentication { id });
        round_trip(&Query::SenderLogo { message: id });
        round_trip(&Query::DkimKey {
            identity: IdentityId::new(2),
        });
        round_trip(&Query::Attachment {
            message: id,
            part: PartId("1.2".to_owned()),
            range: None,
        });
        round_trip(&Query::Attachment {
            message: id,
            part: PartId("1.2".to_owned()),
            range: Some((1024, 512)),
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
        round_trip(&Query::JunkFilter { account });
        round_trip(&Query::SyncStates);
        round_trip(&Query::PendingOperations);
        round_trip(&Query::Identities);
        round_trip(&Query::Outbox);
        round_trip(&Query::Keys);
        round_trip(&Query::ExportKey { id: KeyId::new(1) });
        round_trip(&Query::ExportSecretKey {
            id: KeyId::new(1),
            passphrase: "backup".to_owned(),
        });
        round_trip(&Query::CertificateRequest { id: KeyId::new(1) });
        round_trip(&Query::DiscoverKeys {
            address: EmailAddress::parse("bob@example.org").unwrap(),
        });
        round_trip(&Query::AutocryptPreference { account });
        round_trip(&Query::EncryptionRecommendation {
            account,
            recipients: vec![EmailAddress::parse("bob@example.org").unwrap()],
            reply_to: Some(id),
        });
        round_trip(&Query::AutocryptSetupCode);
        round_trip(&Query::SieveScripts { account });
        round_trip(&Query::Rules { account });
        round_trip(&Query::Vacation { account });
        round_trip(&Query::Quota { account });
        round_trip(&Query::MailboxAcl {
            account,
            mailbox: MailboxId::new(4),
        });
        round_trip(&Query::MailboxAclRights {
            account,
            mailbox: MailboxId::new(4),
            identifier: "bob".to_owned(),
        });
        round_trip(&Response::MailboxAcl(vec![AclEntry {
            identifier: "bob".to_owned(),
            rights: "lrs".to_owned(),
        }]));
        round_trip(&Response::MailboxAclRights(AclRights {
            required: "lr".to_owned(),
            optional: vec!["s".to_owned(), "wi".to_owned()],
        }));
        round_trip(&Command::SetMailboxAcl {
            account,
            mailbox: MailboxId::new(4),
            identifier: "bob".to_owned(),
            rights: "+lrs".to_owned(),
        });
        round_trip(&Command::DeleteMailboxAcl {
            account,
            mailbox: MailboxId::new(4),
            identifier: "bob".to_owned(),
        });
        round_trip(&Query::ReceiptReport { message: id });
        round_trip(&Query::SubmissionCapabilities { account });
        round_trip(&Query::ReceiptPolicy { account });
        round_trip(&Query::DiscoverOAuth {
            issuer: "id.example.org".to_owned(),
        });

        round_trip(&Response::Accounts(vec![stored_account()]));
        round_trip(&Response::ServerSettings(vec![settings()]));
        round_trip(&Response::ServerSettings(Vec::new()));
        round_trip(&Response::ServerSettings(vec![
            ServerSettings::Graph(GraphSettings::default()),
            ServerSettings::Graph(GraphSettings {
                mailbox: Some(EmailAddress::parse("support@example.com").unwrap()),
            }),
            ServerSettings::Gmail(GmailSettings::default()),
        ]));
        round_trip(&Response::ServerSettings(vec![ServerSettings::Jmap(
            JmapSettings {
                session_url: "https://api.fastmail.com/jmap/session".to_owned(),
                username: "ada@example.com".to_owned(),
                auth: Auth::Token,
                account_id: Some("A9".to_owned()),
            },
        )]));
        round_trip(&Response::ServerSettings(vec![ServerSettings::Pop3(
            Pop3Settings {
                incoming: endpoint("pop.example.com", 995, Security::Tls),
                outgoing: endpoint("smtp.example.com", 465, Security::Tls),
                username: "ada".to_owned(),
                auth: Auth::OAuth2(OAuthProvider::Google),
                retention: Pop3Retention::Keep,
                sieve: Some(endpoint("sieve.example.com", 4190, Security::StartTls)),
            },
        )]));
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
        for method in [
            UnsubscribeMethod::OneClick,
            UnsubscribeMethod::Mailto {
                address: "list@example.org".to_owned(),
                subject: Some("remove".to_owned()),
                body: None,
                cc: vec!["copy@example.org".to_owned()],
            },
            UnsubscribeMethod::Web {
                url: "https://list.example.org/u/1".to_owned(),
            },
            UnsubscribeMethod::None,
        ] {
            round_trip(&Response::UnsubscribeMethod(method));
        }
        round_trip(&Response::ExportMessages(Bytes(b"From a b\n".to_vec())));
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
                    note: Some("the chain is incomplete".to_owned()),
                }),
            }),
            receipt_to: Some(person("bob@example.org")),
            unsubscribe: Some(Unsubscribe {
                one_click: true,
                url: Some("https://list.example.org/u/1".to_owned()),
                mailto: None,
            }),
            report: Some(Box::new(Report {
                kind: ReportKind::Delivery,
                reporter: Some("mail.example.org".to_owned()),
                original_message_id: Some("sent@example.com".to_owned()),
                recipients: vec![ReportRecipient {
                    address: "ada@example.org".to_owned(),
                    original_recipient: None,
                    action: Some(DeliveryAction::Failed),
                    status: Some("5.1.1".to_owned()),
                    diagnostic: Some("smtp; 550 5.1.1 no such user".to_owned()),
                    remote_server: Some("mx.example.org".to_owned()),
                    retry_until: None,
                    disposition: Some(ReceiptDisposition {
                        kind: ReceiptKind::Displayed,
                        automatic: false,
                        automatic_action: false,
                        modifiers: vec!["error".to_owned()],
                    }),
                }],
                original_envelope_id: None,
            })),
            protected_headers: Some(Box::new(ProtectedHeaders {
                encrypted: true,
                subject: Some("Plans".to_owned()),
                from: Some(person("bob@example.org")),
                from_mismatch: false,
                to: vec![person("ada@example.org")],
                cc: Vec::new(),
                reply_to: Vec::new(),
                date: Some(1_700_000_000),
                message_id: Some("m1@example.org".to_owned()),
                in_reply_to: vec!["m0@example.org".to_owned()],
                references: vec!["m0@example.org".to_owned()],
            })),
            invitation: Some(Box::new(crate::Invitation {
                method: crate::InvitationMethod::Request,
                uid: "event-1@example.com".to_owned(),
                sequence: 2,
                recurrence_id: Some(crate::EventTime {
                    seconds: 1_765_875_600,
                    zone: crate::EventZone::Utc,
                    all_day: false,
                }),
                stamp: Some(1_764_550_000),
                summary: Some("Planning".to_owned()),
                location: None,
                description: Some("Agenda".to_owned()),
                start: Some(crate::EventTime {
                    seconds: 1_765_875_600,
                    zone: crate::EventZone::Floating,
                    all_day: true,
                }),
                end: None,
                recurrence: Some("FREQ=WEEKLY".to_owned()),
                status: Some(crate::EventStatus::Confirmed),
                comment: None,
                organizer: Some(crate::Participant {
                    address: "ada@example.org".to_owned(),
                    name: None,
                    role: crate::ParticipantRole::Chair,
                    status: crate::ParticipationStatus::Accepted,
                    rsvp: false,
                }),
                attendees: Vec::new(),
                state: crate::InvitationState {
                    cancelled: false,
                    superseded: true,
                    response: Some(InvitationResponse::Tentative),
                },
            })),
        }));
        // A body stored or sent before reports existed has no `report`.
        let older = serde_json::json!({
            "id": id,
            "cc": [],
            "bcc": [],
            "reply_to": [],
            "text": "Hello",
            "html": null,
            "attachments": [],
            "security": null,
            "receipt_to": null,
            "unsubscribe": null,
        });
        let body: MessageBody = serde_json::from_value(older).unwrap();
        assert_eq!(body.report, None);
        assert_eq!(body.protected_headers, None);
        assert_eq!(body.invitation, None);
        assert!(
            !serde_json::to_string(&body).unwrap().contains("report"),
            "an absent report is not written"
        );
        round_trip(&Response::MessageSource(MessageSource {
            id,
            raw: Bytes(b"Subject: x\r\n\r\nbody".to_vec()),
        }));
        round_trip(&Response::MessageAuthentication(authentication()));
        round_trip(&Response::SenderLogo(Some(crate::SenderLogo {
            domain: "example.org".to_owned(),
            selector: "default".to_owned(),
            svg: Bytes(b"<svg/>".to_vec()),
            verified: true,
            certificate: Some(MarkCertificate {
                issuer: "DigiCert, Inc.".to_owned(),
                subject: "Example Org".to_owned(),
                not_before: 1_700_000_000,
                not_after: 1_800_000_000,
            }),
        })));
        round_trip(&Response::SenderLogo(None));
        round_trip(&Response::DkimKey(Some(crate::DkimKeyConfig {
            identity: IdentityId::new(2),
            domain: "example.com".to_owned(),
            selector: "mail".to_owned(),
            algorithm: DkimAlgorithm::Ed25519,
            record_name: "mail._domainkey.example.com".to_owned(),
            record_value: "v=DKIM1; k=ed25519; p=AAAA".to_owned(),
        })));
        round_trip(&Response::Attachment(Bytes(vec![1, 2, 3])));
        round_trip(&Response::Search(SearchResult {
            messages: vec![summary()],
            remote: RemoteSearch::Failed(Failure::new(FailureKind::Unavailable, "offline")),
            snippets: vec![SearchSnippet {
                message: id,
                text: "the <mark>invoice</mark> is due".to_owned(),
            }],
        }));
        round_trip(&Response::Search(SearchResult {
            messages: Vec::new(),
            remote: RemoteSearch::NotRequested,
            snippets: Vec::new(),
        }));
        let junk_filter = JunkFilter {
            account,
            enabled: true,
            junk_trained: 31,
            ham_trained: 20,
            required: 20,
        };
        round_trip(&Response::JunkFilter(junk_filter));
        round_trip(&Response::SyncStates(vec![AccountSync {
            account,
            state: SyncState::Failed(Failure::new(FailureKind::Unavailable, "offline")),
            retry_at: Some(1_764_547_260),
        }]));
        round_trip(&Response::PendingOperations(vec![
            pending_operation(),
            PendingOperation {
                kind: OperationKind::ImportMessages,
                messages: vec![MessageId::new(9), MessageId::new(10)],
                ..pending_operation()
            },
        ]));
        // A summary without the field, as an older engine writes it, reads
        // back as not snoozed.
        let unsnoozed = MessageSummary {
            snoozed_until: None,
            ..summary()
        };
        round_trip(&Response::Thread(vec![unsnoozed.clone()]));
        let mut json = serde_json::to_value(&unsnoozed).unwrap();
        json.as_object_mut().unwrap().remove("snoozed_until");
        assert_eq!(
            serde_json::from_value::<MessageSummary>(json).unwrap(),
            unsnoozed
        );
        round_trip(&Query::ExportMessages {
            messages: vec![MessageId::new(9)],
            format: MessageFormat::Eml,
        });
        assert_eq!(
            serde_json::to_string(&[MessageFormat::Mbox, MessageFormat::Eml]).unwrap(),
            r#"["mbox","eml"]"#
        );
        round_trip(&Response::Identities(vec![identity()]));
        round_trip(&Response::Outbox(vec![outbox_item()]));
        round_trip(&Response::Keys(vec![key()]));
        round_trip(&Response::ExportKey("-----BEGIN PGP".to_owned()));
        round_trip(&Response::ExportSecretKey(SecretKeyExport {
            format: SecretKeyFormat::Pkcs12,
            filename: "ada.p12".to_owned(),
            data: Bytes(vec![0x30, 0x82]),
        }));
        round_trip(&Response::CertificateRequest(
            "-----BEGIN CERTIFICATE REQUEST-----".to_owned(),
        ));
        round_trip(&Response::DiscoveredKeys(vec![DiscoveredKey {
            fingerprint: "AB12".to_owned(),
            addresses: vec!["bob@example.org".to_owned()],
            names: vec!["Bob <bob@example.org>".to_owned()],
            created: 1_700_000_000,
            expires: None,
            origin: KeyOrigin::Wkd,
            held: false,
        }]));
        round_trip(&Response::AutocryptPreference(AutocryptPreference::Mutual));
        round_trip(&Response::EncryptionRecommendation(
            EncryptionRecommendation::Discourage,
        ));
        round_trip(&Response::AutocryptSetupCode(
            "1234-5678-9012-3456-7890-1234-5678-9012-3456".to_owned(),
        ));
        round_trip(&Response::SieveScripts(vec![SieveScript {
            name: "main".to_owned(),
            active: true,
            content: "keep;".to_owned(),
        }]));
        round_trip(&Response::Quota(vec![
            Quota {
                root: String::new(),
                resource: QuotaResource::Storage,
                used: 1,
                limit: Some(2),
            },
            Quota {
                root: "q2".to_owned(),
                resource: QuotaResource::Messages,
                used: 3,
                limit: None,
            },
        ]));
        round_trip(&Response::ReceiptReport(Some(Report {
            kind: ReportKind::Receipt,
            reporter: Some("FluxMail".to_owned()),
            original_message_id: Some("199509192301.23456@example.org".to_owned()),
            recipients: vec![ReportRecipient {
                address: "john@example.com".to_owned(),
                original_recipient: None,
                action: None,
                status: None,
                diagnostic: None,
                remote_server: None,
                retry_until: None,
                disposition: Some(ReceiptDisposition {
                    kind: ReceiptKind::Displayed,
                    automatic: false,
                    automatic_action: true,
                    modifiers: Vec::new(),
                }),
            }],
            original_envelope_id: Some("msg-11".to_owned()),
        })));
        round_trip(&Response::ReceiptReport(None));
        round_trip(&Response::DiscoverOAuth(custom_oauth()));
        round_trip(&Response::Rules(rule_set()));
        round_trip(&Response::Vacation(vacation()));
        round_trip(&Response::Vacation(Vacation::default()));
        round_trip(&Response::SubmissionCapabilities(SubmissionCapabilities {
            max_size: Some(35_882_577),
            dsn: true,
            require_tls: false,
            future_release: Some(crate::HoldLimit {
                max_interval: 86_400,
                max_until: 1_893_553_445,
            }),
            priority: true,
            utf8: true,
            max_recipients: Some(100),
            observed_at: Some(1_764_547_200),
        }));
        round_trip(&Response::ReceiptPolicy(ReceiptPolicy::Ask));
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
                settings: ServerSettings::Gmail(GmailSettings::default()),
                secret: None,
            },
            Command::RemoveAccount { id: account },
            Command::UpdateAccount {
                id: account,
                display_name: "Ada L.".to_owned(),
            },
            Command::DiscardOperation {
                id: OperationId::new(12),
            },
            Command::Authorize {
                account,
                provider: OAuthProvider::Microsoft,
            },
            Command::Authorize {
                account,
                provider: OAuthProvider::Custom(Box::new(custom_oauth())),
            },
            Command::AuthorizeWithDeviceCode {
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
            Command::SetJunkFilter {
                account,
                enabled: true,
            },
            Command::Snooze {
                messages: vec![id],
                until: Some(1_764_633_600),
            },
            Command::Snooze {
                messages: vec![id],
                until: None,
            },
            Command::ImportMessages {
                mailbox: mailbox_id,
                format: MessageFormat::Eml,
                data: Bytes(b"Subject: x\r\n\r\nbody".to_vec()),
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
            Command::MarkMailboxRead {
                mailbox: mailbox_id,
            },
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
            Command::SendLater {
                draft: draft(),
                replaces: None,
                at: 1_764_550_000,
                server_hold: true,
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
            Command::RespondToInvitation {
                account: AccountId::new(7),
                message: id,
                response: InvitationResponse::Declined,
                comment: Some("Away that week".to_owned()),
            },
            Command::Unsubscribe { message: id },
            Command::SetDkimKey {
                identity: IdentityId::new(2),
                domain: "example.com".to_owned(),
                selector: "mail".to_owned(),
                source: crate::DkimKeySource::Generate(DkimAlgorithm::Rsa),
            },
            Command::SetDkimKey {
                identity: IdentityId::new(2),
                domain: "example.com".to_owned(),
                selector: "mail".to_owned(),
                source: crate::DkimKeySource::Import {
                    private_key: "-----BEGIN PRIVATE KEY-----".to_owned(),
                },
            },
            Command::RemoveDkimKey {
                identity: IdentityId::new(2),
            },
            Command::ImportKey(KeyImport {
                account: Some(account),
                data: Bytes(vec![1, 2]),
                passphrase: Some("pw".to_owned()),
            }),
            Command::GenerateKey {
                account,
                options: KeyGeneration {
                    identity: Some(IdentityId::new(2)),
                    scheme: CryptoScheme::Smime,
                    algorithm: Some(KeyAlgorithm::P384),
                    expires_in_days: Some(365),
                    passphrase: Some("pw".to_owned()),
                },
            },
            Command::RemoveKey { id: KeyId::new(1) },
            Command::UnlockKey {
                id: KeyId::new(1),
                passphrase: "pw".to_owned(),
            },
            Command::LockKey { id: KeyId::new(1) },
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
            Command::RenameSieveScript {
                account,
                from: "old".to_owned(),
                to: "new".to_owned(),
            },
            Command::SetRules {
                account,
                rules: rule_set().rules,
            },
            Command::SetRules {
                account,
                rules: Vec::new(),
            },
            Command::SetVacation {
                account,
                vacation: vacation(),
            },
            Command::SendDisposition {
                message: id,
                kind: ReceiptKind::Deleted,
            },
            Command::SetReceiptPolicy {
                account,
                policy: ReceiptPolicy::Never,
            },
            Command::ImportDiscoveredKey {
                address: EmailAddress::parse("bob@example.org").unwrap(),
                fingerprint: "AB12".to_owned(),
            },
            Command::SetKeyVerified {
                fingerprint: "AB12".to_owned(),
                verified: true,
            },
            Command::SetAutocryptPreference {
                account,
                preference: AutocryptPreference::Mutual,
            },
            Command::SendAutocryptSetupMessage {
                account,
                setup_code: "1234-5678-9012-3456-7890-1234-5678-9012-3456".to_owned(),
            },
            Command::ImportAutocryptSetupMessage {
                message: id,
                setup_code: "1234-5678-9012-3456-7890-1234-5678-9012-3456".to_owned(),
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
            Event::NewMail {
                account,
                messages: vec![id],
            },
            Event::JunkFilterChanged(JunkFilter {
                account,
                enabled: false,
                junk_trained: 0,
                ham_trained: 2,
                required: 20,
            }),
            Event::PendingOperationsChanged {
                account,
                operations: vec![pending_operation()],
            },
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
            Event::DeviceCodeIssued {
                account,
                provider: OAuthProvider::Microsoft,
                user_code: "WDJB-MJHT".to_owned(),
                verification_uri: "https://microsoft.com/devicelogin".to_owned(),
                expires_at: 1_764_548_160,
            },
            Event::SieveScriptsChanged {
                account,
                scripts: Vec::new(),
            },
            Event::RulesChanged {
                account,
                rules: rule_set(),
            },
            Event::RulesChanged {
                account,
                rules: RuleSet {
                    host: RuleHost::Unavailable,
                    rules: Vec::new(),
                    editable: false,
                },
            },
            Event::VacationChanged {
                account,
                vacation: vacation(),
            },
            Event::ServerAlert {
                account,
                message: "Your mailbox is over quota".to_owned(),
            },
            Event::SieveWarnings {
                account,
                script: "fluxmail".to_owned(),
                warnings: vec!["line 4: redundant action".to_owned()],
            },
            Event::ReceiptPolicyChanged {
                account,
                policy: ReceiptPolicy::Always,
            },
            Event::SmimeTrustChanged(SmimeTrust {
                authorities: vec![],
                certificates: vec![crate::TrustedCertificate {
                    fingerprint: "AB".repeat(32),
                    address: "ada@example.com".to_owned(),
                }],
            }),
            Event::DirectoriesChanged(vec![Directory {
                id: DirectoryId::new(1),
                name: "Corp".to_owned(),
                host: "ldap.example.com".to_owned(),
                port: 636,
                security: Security::Tls,
                base_dn: "dc=example,dc=com".to_owned(),
                bind_dn: Some("cn=reader,dc=example,dc=com".to_owned()),
            }]),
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
        let json = serde_json::to_value(ServerSettings::Graph(GraphSettings::default())).unwrap();
        assert_eq!(json, serde_json::json!({ "protocol": "graph", "data": {} }));
        // What older versions stored for Gmail, a variant without data.
        let json = serde_json::json!({ "protocol": "gmail" });
        let gmail: ServerSettings = serde_json::from_value(json).unwrap();
        assert_eq!(gmail, ServerSettings::Gmail(GmailSettings::default()));
        assert_eq!(
            serde_json::to_value(&gmail).unwrap(),
            serde_json::json!({ "protocol": "gmail", "data": {} })
        );
        assert_eq!(gmail.auth(), Auth::OAuth2(OAuthProvider::Google));
        assert_eq!(gmail.username(), None);
        assert_eq!(gmail.smtp(), None);
    }

    #[test]
    fn a_draft_from_before_delivery_options_asks_for_neither() {
        let mut json = serde_json::to_value(draft()).unwrap();
        let fields = json.as_object_mut().unwrap();
        assert!(fields.remove("dsn").is_some());
        assert!(fields.remove("require_tls").is_some());
        let old: Draft = serde_json::from_value(json).unwrap();
        assert_eq!(old.dsn, None);
        assert!(!old.require_tls);

        let json = serde_json::json!({
            "notify": { "type": "never" },
        });
        let never: crate::DsnRequest = serde_json::from_value(json).unwrap();
        assert_eq!(never.notify, crate::DsnNotify::Never);
        assert_eq!((never.ret, never.envelope_id), (None, None));
    }

    #[test]
    fn a_draft_from_before_priority_and_headers_has_none() {
        let mut json = serde_json::to_value(draft()).unwrap();
        let fields = json.as_object_mut().unwrap();
        for name in ["priority", "sensitivity", "reply_to", "headers"] {
            assert!(fields.remove(name).is_some(), "{name}");
        }
        let old: Draft = serde_json::from_value(json).unwrap();
        assert_eq!(old.priority, None);
        assert_eq!(old.sensitivity, None);
        assert_eq!(old.reply_to, None);
        assert!(old.headers.is_empty());
    }

    #[test]
    fn settings_and_vacations_from_before_local_rules_read_with_defaults() {
        let stored = r#"{"protocol":"pop3","data":{"incoming":{"host":"pop.example.com","port":995,"security":"tls"},"outgoing":{"host":"smtp.example.com","port":465,"security":"tls"},"username":"ada","auth":{"type":"password"},"retention":"keep"}}"#;
        let ServerSettings::Pop3(pop3) = serde_json::from_str(stored).unwrap() else {
            panic!("not POP3 settings");
        };
        assert_eq!(pop3.sieve, None);
        let old: Vacation = serde_json::from_str(r#"{"enabled":true,"text":"Away"}"#).unwrap();
        assert_eq!((old.days, old.identity), (None, None));
    }

    #[test]
    fn a_mailbox_without_a_size_reads_as_unknown_and_a_known_one_round_trips() {
        let mut json = serde_json::to_value(mailbox()).unwrap();
        assert_eq!(json["size"], 4_096);
        json.as_object_mut().unwrap().remove("size");
        let old: Mailbox = serde_json::from_value(json).unwrap();
        assert_eq!(old.size, None);
        round_trip(&mailbox());
    }

    #[test]
    fn gmail_settings_read_with_and_without_pub_sub() {
        let own = ServerSettings::Gmail(GmailSettings::default());
        for json in [
            serde_json::json!({ "protocol": "gmail" }),
            serde_json::json!({ "protocol": "gmail", "data": null }),
            serde_json::json!({ "protocol": "gmail", "data": {} }),
        ] {
            let read: ServerSettings = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(read, own, "from {json}");
        }
        let push: ServerSettings = serde_json::from_value(serde_json::json!({
            "protocol": "gmail",
            "data": { "pubsub": {
                "topic": "projects/p/topics/mail",
                "subscription": "projects/p/subscriptions/mail-pull",
            } },
        }))
        .unwrap();
        let ServerSettings::Gmail(settings) = &push else {
            panic!("not Gmail settings");
        };
        let pubsub = settings.pubsub.as_ref().unwrap();
        assert_eq!(pubsub.topic, "projects/p/topics/mail");
        assert_eq!(pubsub.subscription, "projects/p/subscriptions/mail-pull");
        assert_eq!(push.auth(), Auth::OAuth2(OAuthProvider::Google));
        round_trip(&push);
        let bad =
            serde_json::json!({ "protocol": "gmail", "data": { "pubsub": { "topic": "t" } } });
        assert!(serde_json::from_value::<ServerSettings>(bad).is_err());
    }

    #[test]
    fn graph_settings_written_before_shared_mailboxes_still_read() {
        let own = ServerSettings::Graph(GraphSettings::default());
        // What older versions stored for Graph, a variant without data.
        for json in [
            serde_json::json!({ "protocol": "graph" }),
            serde_json::json!({ "protocol": "graph", "data": null }),
            serde_json::json!({ "protocol": "graph", "data": {} }),
        ] {
            let read: ServerSettings = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(read, own, "from {json}");
        }
        let text: ServerSettings = serde_json::from_str(r#"{"protocol":"graph"}"#).unwrap();
        assert_eq!(text, own);

        let shared: ServerSettings = serde_json::from_value(
            serde_json::json!({ "protocol": "graph", "data": { "mailbox": "support@example.com" } }),
        )
        .unwrap();
        assert_eq!(
            shared,
            ServerSettings::Graph(GraphSettings {
                mailbox: Some(EmailAddress::parse("support@example.com").unwrap()),
            })
        );
        assert_eq!(shared.auth(), Auth::OAuth2(OAuthProvider::Microsoft));
        round_trip(&shared);

        let bad = serde_json::json!({ "protocol": "graph", "data": { "mailbox": "no address" } });
        assert!(serde_json::from_value::<ServerSettings>(bad).is_err());
    }

    #[test]
    fn summaries_written_before_the_focused_inbox_read_as_unclassified() {
        let mut json = serde_json::to_value(summary()).unwrap();
        assert_eq!(json["focused"], serde_json::json!(true));
        json.as_object_mut().unwrap().remove("focused");
        let old: MessageSummary = serde_json::from_value(json).unwrap();
        assert_eq!(old.focused, None);
    }

    fn certificate() -> CertificateInfo {
        CertificateInfo {
            sha256: "AB".repeat(32),
            subject: "CN=mail.example.com".to_owned(),
            issuer: "CN=Example CA".to_owned(),
            not_before: 1_700_000_000,
            not_after: 1_800_000_000,
            names: vec!["mail.example.com".to_owned()],
        }
    }

    fn network_settings() -> NetworkSettings {
        NetworkSettings {
            proxy: Some(crate::Proxy {
                kind: crate::ProxyKind::Socks5,
                host: "proxy.example.com".to_owned(),
                port: 1080,
                username: Some("ada".to_owned()),
            }),
            authorities: vec![certificate()],
            pins: vec![crate::CertificatePin {
                host: "mail.example.com".to_owned(),
                port: 993,
                kind: crate::PinKind::PublicKey,
                sha256: "CD".repeat(32),
            }],
            mode: crate::ProxyMode::System,
            bypass: vec![".example.com".to_owned(), "10.0.0.0/8".to_owned()],
            accounts: vec![crate::AccountProxy {
                account: crate::AccountId::new(2),
                route: crate::ProxyRoute::Direct,
            }],
            revocation: crate::RevocationPolicy::Off,
        }
    }

    #[test]
    fn network_requests_and_answers_survive_json() {
        round_trip(&Query::NetworkSettings);
        round_trip(&Query::ServerCertificate {
            protocol: ServerProtocol::ManageSieve,
            endpoint: endpoint("imap.example.com", 4190, Security::StartTls),
        });
        round_trip(&Response::NetworkSettings(network_settings()));
        round_trip(&Response::NetworkSettings(NetworkSettings::default()));
        round_trip(&Response::ServerCertificate(vec![certificate()]));
        for command in [
            Command::SetProxy { proxy: None },
            Command::SetProxy {
                proxy: Some(NewProxy {
                    kind: crate::ProxyKind::HttpConnect,
                    host: "proxy.example.com".to_owned(),
                    port: 3128,
                    login: Some(crate::ProxyLogin {
                        username: "ada".to_owned(),
                        password: "hunter2".to_owned(),
                    }),
                }),
            },
            Command::AddTrustedCertificate {
                pem: "-----BEGIN CERTIFICATE-----".to_owned(),
            },
            Command::RemoveTrustedCertificate {
                sha256: "AB".repeat(32),
            },
            Command::PinCertificate {
                host: "mail.example.com".to_owned(),
                port: 993,
                sha256: "AB".repeat(32),
            },
            Command::UnpinCertificate {
                host: "mail.example.com".to_owned(),
                port: 993,
            },
        ] {
            round_trip(&command);
        }
        round_trip(&Event::NetworkSettingsChanged(network_settings()));
    }

    #[test]
    fn plain_security_and_client_certificates_have_stable_wire_names() {
        assert_eq!(
            serde_json::to_value(Security::Plain).unwrap(),
            serde_json::json!("plain")
        );
        let auth = Auth::ClientCertificate(KeyId::new(5));
        let json = serde_json::to_value(&auth).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "type": "client_certificate", "data": 5 })
        );
        assert_eq!(serde_json::from_value::<Auth>(json).unwrap(), auth);
        assert!(!auth.takes_secret());
        assert_eq!(
            serde_json::to_value(FailureKind::UntrustedCertificate).unwrap(),
            serde_json::json!("untrusted_certificate")
        );
    }

    #[test]
    fn a_proxy_password_never_shows_in_debug_output() {
        let command = Command::SetProxy {
            proxy: Some(NewProxy {
                kind: crate::ProxyKind::Socks5,
                host: "proxy.example.com".to_owned(),
                port: 1080,
                login: Some(crate::ProxyLogin {
                    username: "ada".to_owned(),
                    password: "hunter2".to_owned(),
                }),
            }),
        };
        let shown = format!("{command:?}");
        assert!(shown.contains("ada"));
        assert!(!shown.contains("hunter2"));
    }

    #[test]
    fn an_identity_from_before_html_signatures_reads_without_one() {
        let older = serde_json::json!({
            "id": 2,
            "account": 7,
            "name": "Ada",
            "address": "ada@example.com",
            "reply_to": null,
            "signature": "-- \nAda",
            "is_default": true,
        });
        let identity: Identity = serde_json::from_value(older).unwrap();
        assert_eq!(identity.signature_html, None);
        let fields = serde_json::json!({
            "name": "Ada",
            "address": "ada@example.com",
            "reply_to": null,
            "signature": "",
            "is_default": true,
        });
        assert_eq!(
            serde_json::from_value::<IdentityFields>(fields)
                .unwrap()
                .signature_html,
            None
        );
    }

    #[test]
    fn trust_and_directory_requests_round_trip() {
        let directory = Directory {
            id: DirectoryId::new(3),
            name: "Corp".to_owned(),
            host: "ldap.example.com".to_owned(),
            port: 389,
            security: Security::StartTls,
            base_dn: "dc=example,dc=com".to_owned(),
            bind_dn: None,
        };
        let trust = SmimeTrust {
            authorities: vec![],
            certificates: vec![crate::TrustedCertificate {
                fingerprint: "AB".repeat(32),
                address: "ada@example.com".to_owned(),
            }],
        };
        round_trip(&Query::SmimeTrust);
        round_trip(&Query::Directories);
        round_trip(&Query::DirectorySearch {
            query: "ada".to_owned(),
        });
        round_trip(&Response::SmimeTrust(trust));
        round_trip(&Response::Directories(vec![directory]));
        round_trip(&Response::DirectorySearch(vec![DirectoryEntry {
            directory: DirectoryId::new(3),
            name: "Ada Lovelace".to_owned(),
            address: "ada@example.com".to_owned(),
        }]));
        let commands = [
            Command::AddSmimeAuthority {
                pem: "-----BEGIN CERTIFICATE-----".to_owned(),
            },
            Command::RemoveSmimeAuthority {
                sha256: "AB".repeat(32),
            },
            Command::TrustSmimeCertificate {
                fingerprint: "AB".repeat(32),
                address: "ada@example.com".to_owned(),
            },
            Command::UntrustSmimeCertificate {
                fingerprint: "AB".repeat(32),
                address: "ada@example.com".to_owned(),
            },
            Command::AddDirectory(NewDirectory {
                name: "Corp".to_owned(),
                host: "ldap.example.com".to_owned(),
                port: 636,
                security: Security::Tls,
                base_dn: "dc=example,dc=com".to_owned(),
                login: Some(crate::DirectoryLogin {
                    dn: "cn=reader,dc=example,dc=com".to_owned(),
                    password: "hunter2".to_owned(),
                }),
            }),
            Command::RemoveDirectory {
                id: DirectoryId::new(3),
            },
            Command::DiscoverCertificate {
                address: "ada@example.com".to_owned(),
            },
        ];
        for command in &commands {
            round_trip(command);
        }
    }

    #[test]
    fn a_directory_login_does_not_print_its_password() {
        let login = crate::DirectoryLogin {
            dn: "cn=reader".to_owned(),
            password: "hunter2".to_owned(),
        };
        assert!(!format!("{login:?}").contains("hunter2"));
    }

    #[test]
    fn the_revoked_status_and_directory_origin_round_trip() {
        round_trip(&SignatureStatus::Revoked);
        round_trip(&KeyOrigin::Directory);
    }

    #[test]
    fn contacts_and_card_dav_round_trip() {
        use crate::{
            CardDavSettings, Contact, ContactEmail, ContactFields, ContactId, ContactPhone,
            ContactSource,
        };

        let fields = ContactFields {
            name: "Ada Lovelace".to_owned(),
            emails: vec![
                ContactEmail {
                    address: "ada@example.com".to_owned(),
                    label: Some("work".to_owned()),
                },
                ContactEmail {
                    address: "countess@example.org".to_owned(),
                    label: None,
                },
            ],
            phones: vec![ContactPhone {
                number: "+44 20 7946 0958".to_owned(),
                label: Some("cell".to_owned()),
            }],
            organization: "Analytical Engines".to_owned(),
            notes: "Wrote the first program.\nLikes poetry.".to_owned(),
        };
        let contact = Contact {
            id: ContactId::new(7),
            fields: fields.clone(),
            uid: "urn:uuid:5b1d1e3a".to_owned(),
            collected: false,
            uses: 3,
            last_used: Some(1_764_547_200),
            source: Some(ContactSource {
                account: AccountId::new(2),
                addressbook: "Contacts".to_owned(),
            }),
        };
        let settings = CardDavSettings {
            url: "https://dav.example.com".to_owned(),
            username: Some("ada".to_owned()),
        };
        round_trip(&Query::Contacts {
            search: "ada lo".to_owned(),
            limit: 8,
        });
        round_trip(&Query::Contact {
            id: ContactId::new(7),
        });
        round_trip(&Query::ExportVcard {
            ids: vec![ContactId::new(7), ContactId::new(9)],
        });
        round_trip(&Query::CardDav {
            account: AccountId::new(2),
        });
        round_trip(&Response::Contacts(vec![contact.clone()]));
        round_trip(&Response::Contact(contact));
        round_trip(&Response::ExportVcard(Bytes(b"BEGIN:VCARD\r\n".to_vec())));
        round_trip(&Response::CardDav(Some(settings.clone())));
        round_trip(&Response::CardDav(None));
        for command in [
            Command::AddContact {
                fields: fields.clone(),
                account: Some(AccountId::new(2)),
            },
            Command::UpdateContact {
                id: ContactId::new(7),
                fields,
            },
            Command::RemoveContact {
                id: ContactId::new(7),
            },
            Command::ImportVcard {
                data: Bytes(b"BEGIN:VCARD\r\nEND:VCARD\r\n".to_vec()),
            },
            Command::SetCardDav {
                account: AccountId::new(2),
                settings: Some(settings.clone()),
                password: Some("hunter2".to_owned()),
            },
            Command::SyncContacts {
                account: AccountId::new(2),
            },
        ] {
            round_trip(&command);
        }
        round_trip(&Event::ContactsChanged);
        round_trip(&Event::CardDavChanged {
            account: AccountId::new(2),
            settings: Some(settings),
        });
        // A client that sends only an address, and a command without the
        // optional fields, read as the fields they leave out being empty.
        let command: Command = serde_json::from_str(
            r#"{"type":"add_contact","data":{"fields":{"emails":[{"address":"a@b.c"}]}}}"#,
        )
        .unwrap();
        assert_eq!(
            command,
            Command::AddContact {
                fields: ContactFields {
                    emails: vec![ContactEmail {
                        address: "a@b.c".to_owned(),
                        label: None,
                    }],
                    ..ContactFields::default()
                },
                account: None,
            }
        );
    }
}
