use serde::{Deserialize, Serialize};

use crate::{
    AbuseKind, Account, AccountId, AccountSync, AclEntry, AclRights, AutocryptPreference, Bytes,
    Calendar, CalendarEvent, CalendarEventDraft, CalendarEventId, CalendarId, CalendarOccurrence,
    CardDavSettings, CertificateInfo, CodeExposure, Contact, ContactFields, ContactGroup,
    ContactId, ContactPage, ContactPageRequest, CustomOAuth, Directory, DirectoryEntry,
    DirectoryId, DiscoveredCertificate, DiscoveredKey, DkimKeyConfig, DkimKeySource, Draft,
    EmailAddress, EncryptionRecommendation, Endpoint, Failure, FlagChange, Identity,
    IdentityFields, IdentityId, InvitationResponse, JmapAccount, JunkFilter, KeyGeneration, KeyId,
    KeyImport, KeyInfo, KeyPublication, KeyPublishTarget, KeyRevocationReason, Keyserver, Mailbox,
    MailboxId, MailboxRole, MessageAuthentication, MessageBody, MessageFormat, MessageId,
    MessageScope, MessageSource, MessageSummary, NetworkSettings, NewAccount, NewDirectory,
    NewProxy, NewProxyRoute, OAuthProvider, OperationId, OutboxId, OutboxItem, PartId,
    PendingOperation, ProxyMode, Quota, QuotaLimit, QuoteRequest, ReceiptPolicy, RemoteContentRule,
    Report, RevocationPolicy, Rule, RuleSet, SavedSearch, SavedSearchId, Search, SearchResult,
    SecretKeyExport, SenderLogo, ServerProtocol, ServerSettings, SharingPrincipal, SieveScript,
    SmimeTrust, SubmissionCapabilities, SyncState, ThreadId, ThreadNode, ThreadSummary,
    UnsubscribeMethod, Vacation,
};

use crate::{
    DomainIcon, DomainLogo, EventTime, KeywordHue, MergeRequest, ReplyReminder, RetentionPolicy,
    Tag, TagId, Template, TemplateDraft, TemplateId, TemplateRequest, TranslationRequest,
    TranslationResult,
};

/// A read. The engine answers each with exactly one [`Response`] variant:
/// the one named like the query.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Query {
    /// Every account, in the order they were added.
    Accounts,
    /// A local review for [`Command::RemoveAccountChecked`].
    AccountRemovalImpact(AccountId),
    /// Local outbox entries that would send or upload mail to a different
    /// host or login. This inspection does not sign in or take a password.
    OutgoingServerChange {
        account: AccountId,
        settings: Box<ServerSettings>,
    },
    /// The servers an address most likely uses, best first: a known
    /// provider's, else what the domain publishes (Mozilla autoconfig, DNS
    /// SRV, Exchange and Microsoft autodiscover, JMAP well-known). Several
    /// entries mean the address can be set up in more than one way (Microsoft
    /// 365: Graph, then IMAP); the client tries them in order. Empty when
    /// nothing is known; the person enters the servers instead.
    ServerSettings {
        address: EmailAddress,
    },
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
        /// The account whose server this is: it is reached by that
        /// account's route. `None` follows the app's proxy.
        #[serde(default)]
        account: Option<AccountId>,
    },
    /// Every account's folders, by account in the order they were added.
    Mailboxes,
    /// Populate missing metadata only. Pass `next` as `before` even when no
    /// files were found; no network lookups are performed by AttachmentResults.
    RefreshAttachmentIndex {
        account: Option<AccountId>,
        before: Option<MessageId>,
        limit: u32,
        /// Carry the previous page's failures. An explicit refresh starts
        /// with an empty list so a recovered account can be queried again.
        #[serde(default)]
        cached_only: Vec<AccountId>,
        /// Also download the messages whose server does not tell what files
        /// they hold. It costs a request each, and all but the heaviest are
        /// transferred whole.
        #[serde(default)]
        download: bool,
    },
    /// How far the account's old mail was looked through. Asks no server.
    AttachmentArchive {
        account: AccountId,
    },
    /// Looks through one batch of the account's mail that is older than what
    /// is stored, and answers how far that came. The messages are not stored,
    /// only the names and sizes of their files. Ask again to go on.
    ScanAttachmentArchive {
        account: AccountId,
    },
    /// Stores one message of the archive and lists its files, so that they
    /// can be read like any other's. The answer has no files when they could
    /// not be listed. `None` when its server has the message no more: the
    /// archive has forgotten it then.
    OpenArchived {
        id: crate::ArchivedId,
    },
    /// A page of complete groups in a stable order, of stored mail and of
    /// the files found in old mail. Restart at zero if the revision differs
    /// from the preceding page.
    AttachmentResults {
        filter: crate::AttachmentFilter,
        offset: u32,
        limit: u32,
    },
    /// Catalog files of this exact message in this account. Only locally
    /// stored metadata and MIME sources are consulted. A listed file may
    /// still need to be downloaded if the caller chooses to use it.
    LocalMessageFiles {
        account: AccountId,
        message: MessageId,
    },
    /// Compare selected catalog entries using local bytes only.
    CompareAttachments {
        files: Vec<crate::AttachmentRef>,
    },
    /// Read a catalogued part already on this device. No remote fallback.
    LocalAttachmentPreview {
        source: crate::AttachmentRef,
        remaining: u64,
    },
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
    /// Up to `limit` senders (or sender domains) of the messages `scope`
    /// lists, the one with the newest message first, after `before` when
    /// given (the [cursor](crate::SenderGroup::cursor) of the previous
    /// page's last group).
    SenderGroups {
        scope: MessageScope,
        by: crate::SenderGrouping,
        before: Option<crate::SenderGroupCursor>,
        limit: u32,
    },
    /// A page of the messages a scope lists, or of the pinned ones or one
    /// sender group's among them, newest first. Unlike
    /// [`Messages`](Self::Messages), its cursor outlives the message it was
    /// taken from.
    ScopePage(crate::ScopePageRequest),
    /// Local mail, grouped or filtered for a specific inbox task.
    Organizer(crate::OrganizerQuery),
    /// Up to twenty distinct labels on this account's current tasks.
    /// Newest messages first, with literal substring matching.
    TaskLabels {
        account: AccountId,
        field: crate::TaskLabelField,
        text: String,
    },
    MessageRecord(MessageId),
    /// Review versions and locally available evidence for the sent request.
    ReviewRegister(MessageId),
    /// The selected mailbox from local state, without connecting to a server.
    TransferMailbox(AccountId),
    RecordArchive(AccountId),
    /// Independently importable JSON documents of at most 240 KiB each.
    /// Keeps all folders of a message together under the usual account limit.
    /// Returns at least one part, including for an empty account. Only the
    /// first part counts skipped messages.
    RecordArchiveParts(AccountId),
    RecordImportPreview(Bytes),
    /// Counts local copies only. Never starts a sync or remote search.
    LocalMailCoverage(crate::SearchScope),
    AttachmentCache,
    /// Only the temporary and offline-kept parts for this account.
    AccountAttachmentCache(AccountId),
    /// A page of what some senders have in the folders of one role, newest
    /// first: each copy that lies there, whatever other folders or labels
    /// hold the message too, and also those the folder's list leaves out
    /// (set aside, snoozed, kept out of the inbox). Drafts are left out.
    SenderCopies(crate::SenderCopies),
    /// Whether strangers are screened, and the senders decided about.
    SenderPolicies,
    /// The strangers whose mail waits for a decision, the one with the
    /// newest message first.
    ScreenedSenders,
    /// Every stored message of a conversation as a tree of replies, across
    /// the account's folders: depth first, the first message of each branch
    /// at depth 0, the replies to a message right after it, siblings oldest
    /// first. The tree follows the `References` and `In-Reply-To` headers
    /// (JWZ threading); a message that names a parent never stored hangs
    /// from its nearest stored ancestor, or starts a branch.
    Thread {
        id: ThreadId,
    },
    /// Other stored messages in the reader's conversation, newest first.
    /// Pass the returned date/id cursor unchanged to continue across folders.
    ThreadPage {
        id: ThreadId,
        exclude: MessageId,
        after: Option<crate::CorrespondenceCursor>,
        limit: u32,
    },
    /// How the message's list can be left, as [`Command::Unsubscribe`] would
    /// act on it now. Reads the source and, for a one-click offer, checks the
    /// message's DKIM signature (which asks DNS).
    UnsubscribeMethod {
        message: MessageId,
    },
    /// Review only the original mailto alternative, even if POST is available.
    /// Returns `None` as the method when there is no valid mailto.
    UnsubscribeMail {
        message: MessageId,
    },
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
    MessageBody {
        id: MessageId,
    },
    /// Content for display. Leaves one-click verification to
    /// `UnsubscribeMethod` so opening a list message needs no DNS lookup
    /// for its unsubscribe headers. `local_only` returns `None` rather
    /// than requesting a missing body from the mail server.
    ReaderBody {
        id: MessageId,
        local_only: bool,
    },
    /// A message's sanitized HTML with remote HTTPS resources allowed for this
    /// single view, without adding the sender to the allow list.
    RemoteHtml {
        id: MessageId,
    },
    /// A message's raw source, fetched from the server the first time.
    MessageSource {
        id: MessageId,
    },
    /// Offline reading preview. Only consults local metadata, newest first.
    /// Removed copies are absent. Never marks anything read.
    MailOriginals(crate::OriginalScope),
    /// Fetch one confirmed source through its account's worker and return its
    /// stored length without transporting the content to the UI.
    DownloadOriginal {
        message: MessageId,
        mailbox: MailboxId,
        generation: u64,
    },
    /// RFC 5322 bytes for forwarding as an attachment, without the original
    /// message's Bcc and Resent-Bcc fields.
    ForwardedMessage {
        id: MessageId,
    },
    /// How a message authenticates: its DKIM signatures, ARC chain, what
    /// the account's own server reports and the DMARC verdict. Computed on
    /// demand from the source and DNS.
    MessageAuthentication {
        id: MessageId,
    },
    /// The brand logo (BIMI) the message's author domain earned, if any.
    SenderLogo {
        message: MessageId,
    },
    /// Every sender domain's brand logo the engine learned from a message
    /// that earned it ([`Query::SenderLogo`], [`Command::CheckSenderLogo`]
    /// and the mail that arrives), by domain. Changes come as
    /// [`Event::SenderLogoChanged`].
    SenderLogos,
    /// Every sender domain's website icon the engine fetched
    /// ([`Command::FetchSiteIcon`]), by domain. Changes come as
    /// [`Event::SiteIconChanged`].
    SiteIcons,
    /// The identity's DKIM signing setup, with the DNS record that
    /// publishes its key; `None` when the identity does not sign.
    DkimKey {
        identity: IdentityId,
    },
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
    /// The local generation before starting a reader operation.
    AttachmentGeneration {
        message: MessageId,
    },
    /// One answer per requested file, in request order.
    ValidateAttachments {
        files: Vec<crate::AttachmentRef>,
    },
    /// Register before fetching so even an immediate cancellation has an owner.
    BeginAttachmentRetention,
    SetAttachmentRetained {
        source: crate::AttachmentRef,
        retained: bool,
        operation: u64,
    },
    /// Start a private copy. The owner must release its token even on abort.
    BeginAttachmentStage {
        size: u64,
    },
    /// Append only at the current offset; no empty or oversized writes.
    AppendAttachmentStage {
        #[debug(skip)]
        token: String,
        offset: u64,
        bytes: Bytes,
    },
    /// Publish a copy only once, at the exact declared length.
    FinishAttachmentStage {
        #[debug(skip)]
        token: String,
    },
    /// Whole-file staging from older clients may not have a probe.
    StagedAttachmentProbe {
        #[debug(skip)]
        token: String,
    },
    /// Stage a private, immutable editor copy, returning its opaque token.
    StageAttachment {
        bytes: Bytes,
    },
    StagedAttachment {
        #[debug(skip)]
        token: String,
    },
    /// Like `Attachment`, but reject reused part numbers after a source change.
    IndexedAttachment {
        message: MessageId,
        generation: u64,
        part: PartId,
        range: Option<(u64, u64)>,
    },
    /// Messages matching a search, newest first, with what asking the
    /// servers came to.
    Search(Search),
    /// Search one account, using the server only while the approved address
    /// and credential-free settings still match its live connection. Repeat
    /// the original target on every page. A stale target yields local hits.
    SearchChecked {
        search: Search,
        #[debug(skip)]
        address: EmailAddress,
        #[debug(skip)]
        settings: ServerSettings,
    },
    /// Local messages with exact matches in the stored From, To or Cc fields.
    Correspondence(crate::Correspondence),
    /// For each entry of `people`, one person's complete addresses, how
    /// much local mail [`Query::Correspondence`] lists for them in every
    /// direction; one answer per entry, in order.
    CorrespondenceStats {
        people: Vec<Vec<String>>,
    },
    /// The current local summary of a single message.
    MessageSummary {
        id: MessageId,
    },
    /// Check only downloaded Sent headers and local outgoing replies.
    ReplyActivity {
        source: crate::ReplySource,
    },
    /// An account's local junk filter: whether it is on and how much it has
    /// learned.
    JunkFilter {
        account: AccountId,
    },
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
    ExportKey {
        id: KeyId,
    },
    /// A secret key for backup: an armored OpenPGP secret key or a PKCS #12
    /// file, protected by `passphrase`, which must not be empty. A key
    /// stored protected needs [`Command::UnlockKey`] first.
    ExportSecretKey {
        id: KeyId,
        #[debug(skip)]
        passphrase: String,
    },
    /// The PKCS #10 request (PEM) a certificate authority issues the
    /// certificate for, from an S/MIME key pair [generated
    /// here](Command::GenerateKey). Needs the key unlocked when protected.
    CertificateRequest {
        id: KeyId,
    },
    /// The account's Sieve scripts, read from its ManageSieve server.
    SieveScripts {
        account: AccountId,
    },
    /// The account's filter rules and who runs them: the server's own, a
    /// Sieve script FluxMail keeps for the account, or nobody yet. Reads
    /// the server (and, for folders, what is stored here).
    Rules {
        account: AccountId,
    },
    /// The account's automatic reply, as its server (or its Sieve script)
    /// has it. Refused with [`FailureKind::Unsupported`](crate::FailureKind)
    /// when nothing can send one for the account.
    Vacation {
        account: AccountId,
    },
    /// The account's quotas, read from its server.
    Quota {
        account: AccountId,
    },
    /// What the read receipt (MDN, RFC 8098) a message carries says, as a
    /// [`Report`] of kind [`ReportKind::Receipt`](crate::ReportKind::Receipt);
    /// `None` when the message is not a receipt. The engine reads it from
    /// the stored message for every account; a JMAP server's own `MDN/parse`
    /// (RFC 9007) only adds what the text does not show.
    ReceiptReport {
        message: MessageId,
    },
    /// Whether the message's request for a read receipt is still open: not
    /// answered, declined, ignored or queued. It needs no message text, and
    /// does not say whether the message asks for a receipt at all; that is
    /// [`MessageBody::receipt_to`](crate::MessageBody::receipt_to).
    ReceiptPending {
        message: MessageId,
    },
    /// The address the message itself names for abuse reports, which
    /// [`Command::ReportAbuse`] without `to` sends to. Its sender chose it.
    AbuseContact {
        message: MessageId,
    },
    /// Whether a notification that quotes the message's subject and preview
    /// could show a one-time code. Reads the text, from the server when it
    /// is not stored.
    CodeExposure {
        id: MessageId,
    },
    /// What sending through the account accepts: DSN, REQUIRETLS, delayed
    /// release, priority, its size and recipient limits. SMTP accounts
    /// answer from what the server announced the last time the engine
    /// connected to it, and connect once to ask when there is none yet.
    SubmissionCapabilities {
        account: AccountId,
    },
    /// What the account does with read receipts it is asked for.
    ReceiptPolicy {
        account: AccountId,
    },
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
    DirectorySearch {
        query: String,
    },
    /// S/MIME certificates the directories hold for `address` that mail to
    /// it can be encrypted with. Reads the network; nothing is imported.
    /// Empty when no directory that answers has one.
    DiscoverCertificates {
        address: String,
    },
    /// OpenPGP keys published for an address: Web Key Directory (the
    /// advanced, then the direct method), then each keyserver of
    /// [`Query::Keyservers`] in order. Reads the network; nothing is
    /// imported. Only keys with a user id for the address are found.
    DiscoverKeys {
        address: EmailAddress,
    },
    /// What an account tells correspondents about encrypting to it.
    AutocryptPreference {
        account: AccountId,
    },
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
    DiscoverOAuth {
        issuer: String,
    },
    /// The contacts that match `search`, best match first, for address
    /// autocomplete and the address book list. A word of `search` matches
    /// the start of the contact's name, of a word in it, or of an address
    /// (and of the parts of one, split at `.`, `-`, `_` and `@`); every word
    /// must match. A contact the person saved ranks before one the engine
    /// collected; each group ranks by how often and how recently the person
    /// wrote to the contact. An empty `search` lists the whole address book
    /// in that order. At most `limit` contacts, and never more than
    /// `MAX_PAGE_SIZE` of the engine; 0 asks for that many.
    Contacts {
        search: String,
        limit: u32,
    },
    /// A sorted page of photo-free contact summaries within the requested scope.
    ContactPage {
        request: ContactPageRequest,
    },
    /// Saved contacts grouped by physical book, organization and department.
    ContactTeams,
    /// Every visible card holding this exact address, ignoring ASCII case.
    /// Saved cards precede collected cards, then by id.
    ContactsByEmail {
        address: String,
    },
    /// Configured accounts that can hold a newly added contact now.
    ContactAccounts,
    /// Local mail contact collection policy, independent of address book sync.
    RememberRecipients,
    /// The lowercase addresses removed from the collected contacts, which
    /// mail does not collect again, sorted.
    ForgottenAddresses,
    /// One contact. Refused with
    /// [`FailureKind::NotFound`](crate::FailureKind) when there is none.
    Contact {
        id: ContactId,
    },
    /// Checks the selected list rows against their current cards and
    /// returns opaque versions for a batch deletion confirmation. The
    /// versions are in contact ID order, independent of selection order.
    ContactRemovalReview {
        people: Vec<crate::ContactSummary>,
    },
    /// Checks the entire file without writing. Conflicting versions of a
    /// UID or a contact/group collision are refused before any import.
    VcardImportReview {
        data: Bytes,
    },
    /// Preview a local employee roster without searching any remote directory.
    ContactRosterReview {
        #[debug(skip)]
        rows: Vec<crate::ContactRosterRow>,
    },
    /// The contacts and contact groups as one vCard file (RFC 6350), in the
    /// order of `ids`; an id that does not exist is refused. An empty `ids`
    /// exports every contact the person saved (not the collected ones) and
    /// every group.
    ExportVcard {
        ids: Vec<ContactId>,
    },
    /// The CardDAV server of an account; `None` when it has none.
    CardDav {
        account: AccountId,
    },
    /// Finds the CardDAV server of an account by trying its provider's
    /// preset, published autoconfig documents, DNS SRV records and the
    /// domain's well-known URL, in that order, signing in with `username`
    /// and `password` when given and with the account's login and mail
    /// password otherwise. Answers with the first server that lists its
    /// address books, or `None` when none works or no credentials can be
    /// tried. A login the servers refused answers with an authentication
    /// failure instead.
    DiscoverCardDav {
        account: AccountId,
        username: Option<String>,
        #[debug(skip)]
        password: Option<String>,
    },
    /// Every calendar: the local ones and each account's invitation calendar,
    /// oldest first.
    Calendars,
    /// Current local options for the active mailbox of each account.
    CalendarHolds,
    /// Up to five upcoming occurrences with the same rules and exceptions
    /// as the saved calendar. Does not create an event or arm reminders.
    /// The viewer's zone is an IANA name or a fixed ±HH:MM offset.
    CalendarRepeatPreview {
        pattern: Box<crate::CalendarPattern>,
        from: i64,
        zone: String,
    },
    /// Review a reusable schedule without changing its local copy.
    CalendarSchedule {
        calendar: CalendarId,
        source: crate::ScheduleSource,
        data: Bytes,
    },
    CalendarScheduleNames {
        calendar: CalendarId,
    },
    /// Read an iCalendar file without changing a calendar or sending invitations.
    CalendarImportPreview {
        calendar: CalendarId,
        data: Bytes,
    },
    /// A calendar, or one series in it, as an iCalendar file.
    CalendarExport {
        calendar: CalendarId,
        event: Option<CalendarEventId>,
    },
    /// A standalone iCalendar copy of the reviewed occurrence. Do not
    /// include participants, private notes, reminders or the original UID.
    CalendarShare {
        occurrence: Box<CalendarOccurrence>,
        #[serde(default)]
        zone: Option<String>,
        #[serde(default)]
        include_location: bool,
    },
    /// Formal changes are available only for a verified single meeting in
    /// the same mailbox and with the same identity and participant list.
    CalendarMeetingReview {
        account: AccountId,
        event: CalendarEventId,
        instance: i64,
    },
    /// The identity of a locally authored, fully accepted meeting, if its
    /// version, time and guests still match. No addresses or mail needed.
    CalendarOrganizer {
        account: AccountId,
        event: CalendarEventId,
        instance: i64,
    },
    /// Instances of the events of enabled calendars between `from` and `to`
    /// (seconds since the Unix epoch), with recurring events expanded.
    /// `zone` is the IANA name or fixed ±HH:MM offset for floating times.
    /// With `None` they are read as UTC.
    CalendarEvents {
        from: i64,
        to: i64,
        #[serde(default)]
        zone: Option<String>,
    },
    /// One event (`None` when there is none), with its recurrence rules as
    /// stored.
    CalendarEvent {
        id: CalendarEventId,
    },
    /// Resolves a delivered reminder to the current occurrence. Returns
    /// None after the occurrence ends, changes time or is no longer visible.
    CalendarReminder {
        #[debug(skip)]
        token: String,
    },
    /// A draft that quotes a stored message, to answer or forward it: the
    /// recipients, the subject, the quoted text and HTML, and for a forward
    /// the original's files. Nothing is saved: the client edits the draft
    /// and sends it back with [`Command::SendMessage`] or
    /// [`Command::SaveDraft`].
    QuotedDraft {
        request: QuoteRequest,
    },
    /// A message written here, taken apart so that it can be edited again:
    /// one saved among the drafts, or one in the outbox that no server has
    /// taken. Nothing changes: the client saves or sends the draft with
    /// [`EditableDraft::replaces`](crate::EditableDraft::replaces), and
    /// takes an outbox entry back itself ([`Command::TakeBackOutgoing`]).
    ///
    /// Refused with [`FailureKind::Conflict`](crate::FailureKind::Conflict)
    /// while the entry is being sent or a server holds it, with
    /// [`FailureKind::Unconfirmed`](crate::FailureKind::Unconfirmed) when it
    /// may have been sent, and with
    /// [`FailureKind::InvalidInput`](crate::FailureKind::InvalidInput) when no
    /// usable key here opens the message or a draft cannot hold what the
    /// message is, such as an invitation.
    EditableDraft {
        source: crate::DraftSource,
        /// The compose window the draft is for.
        compose: crate::ComposeId,
    },
    /// The senders and domains whose messages may load remote content.
    RemoteContentRules,
    /// The revocation certificate of a revoked key, armored: the public
    /// key's primary key with its revocation signature, which a keyserver
    /// or a correspondent takes to learn the revocation. Refused when the
    /// key is not revoked ([`Command::RevokeKey`]).
    RevocationCertificate {
        id: KeyId,
    },
    /// The mail accounts of the JMAP server `account` is signed in to that
    /// the signed-in person may open: their own and those shared with them,
    /// with the ids that [`JmapSettings::account_id`](crate::JmapSettings)
    /// names. Refused with [`FailureKind::Unsupported`](crate::FailureKind)
    /// for an account that is not a JMAP one.
    JmapAccounts {
        account: AccountId,
    },
    /// The JMAP mailbox selected for this account's local cache. Only
    /// the opaque id within this login is returned. None before the
    /// server has resolved an initial default.
    JmapOpenedAccount {
        account: AccountId,
    },
    /// The messages the server holds for later of an `account` whose mailbox
    /// is no longer available: nothing can cancel them or learn what becomes
    /// of them. Empty while the mailbox is available. Answered with
    /// [`Response::Outbox`]; see [`Command::OpenMailbox`].
    StrandedOutgoing {
        account: AccountId,
    },
    /// The principals (RFC 9670) a mailbox of the JMAP account can be shared
    /// with, whose ids are the identifiers of
    /// [`Query::MailboxAcl`] entries. Refused with
    /// [`FailureKind::Unsupported`](crate::FailureKind) for an account whose
    /// server has no principals.
    SharingPrincipals {
        account: AccountId,
    },
    /// The colors the account's server gives its keywords (Outlook
    /// categories). A server without keyword colors is refused with
    /// [`FailureKind::Unsupported`](crate::FailureKind).
    KeywordColors {
        account: AccountId,
    },
    /// The saved searches (smart folders), by name regardless of case.
    SavedSearches,
    /// The tags, by name regardless of case.
    Tags,
    /// The contact groups of the address book, by name. Ask again after
    /// [`Event::ContactsChanged`].
    ContactGroups,
    /// Compare the saved contacts of one team with a local group. Only a
    /// [`crate::ContactScope::Team`] scope is accepted.
    ContactGroupReview {
        id: ContactId,
        #[debug(skip)]
        scope: crate::ContactScope,
    },
    /// The keyservers the engine looks keys up on, in the order it asks
    /// them ([`Query::DiscoverKeys`]) and publishes to
    /// ([`Command::PublishKey`]). Until [`Command::SetKeyservers`] is used,
    /// the one default: `https://keys.openpgp.org`, a verifying keyserver.
    Keyservers,
    /// Every key the person published and how far each came, in the order
    /// the publications were started.
    KeyPublications,
    /// The message templates, by name regardless of case.
    Templates,
    /// Latest local batch for this mailbox, strictly before the cursor if set.
    MergeHistory {
        account: AccountId,
        before: Option<OutboxId>,
    },
    /// A local group or a team viewed from one sending identity. No
    /// message is created, and no remote directory lookup is performed.
    ContactMergeReview {
        #[debug(skip)]
        source: crate::ContactMergeSource,
    },
    /// A draft made of a template: its subject and bodies with the
    /// request's values filled in. Nothing is saved; the draft is sent back
    /// as [`Command::SendMessage`] or kept as a draft.
    TemplateDraft {
        request: TemplateRequest,
    },
    /// The reply reminders, soonest first.
    ReplyReminders,
    /// Visible To recipients and local reply evidence on one sent message.
    ReplyAudience(MessageId),
    /// The retention policies, by folder.
    RetentionPolicies,
    /// A read-only run of the same selection used for scheduled cleanup.
    RetentionPreview(RetentionPolicy),
    /// Writes every message of a folder to `path` through the host the
    /// engine runs in, a piece at a time, so that a folder larger than memory
    /// exports: [`ArchiveFormat::Mbox`](crate::ArchiveFormat) makes one mbox
    /// file, [`ArchiveFormat::Maildir`](crate::ArchiveFormat) a Maildir
    /// directory. A message whose text is not stored is fetched from its
    /// server first, like [`Query::MessageSource`]. A file that is half
    /// written when the export fails is not left behind. Refused with
    /// [`FailureKind::Unsupported`](crate::FailureKind) by a host that cannot
    /// write files.
    ExportMailbox {
        mailbox: MailboxId,
        format: crate::ArchiveFormat,
        path: String,
    },
    /// As [`Query::ExportMailbox`] for every selectable folder of an
    /// account: with `Mbox` into the directory `path`, one file per folder;
    /// with `Maildir` as a Maildir++ tree below `path`.
    ExportAccount {
        account: AccountId,
        format: crate::ArchiveFormat,
        path: String,
    },
    /// Streams a folder, account or explicit selection through the host's
    /// file writer. The caller supplies a new staging path and decides
    /// whether to keep the result after inspecting the report. Use that same
    /// path for [progress](Event::ExportProgress) and [cancellation](Command::StopExport).
    ExportArchive {
        scope: crate::ArchiveScope,
        format: crate::ArchiveFormat,
        source: crate::ArchiveSource,
        path: String,
    },
    /// Writes messages to a path through the host the engine runs in, a
    /// piece at a time, so that a folder larger than memory exports. A folder
    /// or single messages make one mbox file
    /// ([`ArchiveFormat::Mbox`](crate::ArchiveFormat)) or a Maildir directory
    /// ([`ArchiveFormat::Maildir`](crate::ArchiveFormat)); an account makes a
    /// directory with one file per folder, or a Maildir++ tree. A message
    /// whose text is not stored is fetched from its server first, like
    /// [`Query::MessageSource`]. A server that cannot be reached for a moment
    /// is asked again for about two minutes before the export fails. A file
    /// that is half written then is not left behind. Announces
    /// [`Event::ExportProgress`] and ends early with
    /// [`Command::StopExport`]. Refused with
    /// [`FailureKind::Unsupported`](crate::FailureKind) by a host that cannot
    /// write files.
    ExportMail(crate::ExportRequest),
    /// A backup of the engine's settings as one JSON file with a format
    /// version: the accounts with their server settings (never a password
    /// or token), identities, rules and automatic replies, the proxy and
    /// trust settings, local contacts, saved searches, junk filter switches,
    /// the public keys and certificates with their verification, and the
    /// new mail settings. Secret keys are in it only with a
    /// `secret_key_passphrase`, protected by it (a locked key, or one the
    /// engine cannot export, is left out and named in the warnings). Mail is
    /// not part of it: see [`Query::ExportMail`].
    ExportBackup {
        #[serde(default)]
        #[debug(skip)]
        secret_key_passphrase: Option<String>,
    },
    /// Whether the settings changed on this device since `state`
    /// ([`Event::SettingsApplied`]) was written.
    SettingsEdited {
        state: Option<Bytes>,
        #[serde(default)]
        left_out: Vec<EmailAddress>,
    },
    /// Merges this device's settings with the copy that the person's devices
    /// share, setting by setting: what changed on one side since `state`
    /// wins, and this device wins where both changed. Where there is no
    /// `state` to tell, the two stay as they are. Changes nothing here: the
    /// answer goes to the shared copy, then to [`Command::ApplySettings`].
    ///
    /// The shared copy never holds a password, a token, a secret key, or
    /// what this device trusts (authorities, pins, verified keys). Automatic
    /// replies and rules that send mail stay out as well: each device would
    /// send its own. Rules and replies a mail server keeps are not in it,
    /// because every device sees them there.
    MergeSettings {
        /// The shared copy; `None` when there is none yet.
        cloud: Option<Bytes>,
        state: Option<Bytes>,
        /// Accounts of this device that are not shared. What the copy holds
        /// of them stays as it is.
        #[serde(default)]
        left_out: Vec<EmailAddress>,
        /// Accounts to take out of the shared copy.
        #[serde(default)]
        remove: Vec<EmailAddress>,
    },
    /// Which folders announce new mail and which senders are marked.
    NewMailSettings,
    /// Translates text segments with the requested translation provider.
    Translate(TranslationRequest),
    /// The proxy [`ProxyMode::System`] follows, read from the system now.
    /// Connections opened afterwards use what was found.
    SystemProxy,
    /// Looks up whether the DNS record of the identity's DKIM key
    /// ([`DkimKeyConfig::record_name`]) can be found and publishes that key.
    /// Fails for an identity without a key, and with
    /// [`FailureKind::Unavailable`](crate::FailureKind) when the lookup gets
    /// no answer.
    DkimPublication {
        identity: IdentityId,
    },
    /// The quota roots of an IMAP account with every limit they hold, for
    /// changing them with [`Command::SetQuota`]: unlike [`Query::Quota`], it
    /// names the roots without a limit and the limits FluxMail has no name
    /// for. Refused with [`FailureKind::Unsupported`](crate::FailureKind)
    /// for an account whose limits cannot be set.
    QuotaRoots {
        account: AccountId,
    },
}

/// The answer to a [`Query`].
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Response {
    Accounts(Vec<Account>),
    AccountRemovalImpact(crate::AccountRemovalImpact),
    OutgoingServerChange(Vec<OutboxId>),
    ServerSettings(Vec<ServerSettings>),
    NetworkSettings(NetworkSettings),
    ServerCertificate(Vec<CertificateInfo>),
    Mailboxes(Vec<Mailbox>),
    Messages(Vec<MessageSummary>),
    RefreshAttachmentIndex(crate::AttachmentProgress),
    AttachmentArchive(crate::ArchiveProgress),
    ScanAttachmentArchive(crate::ArchiveProgress),
    OpenArchived(Option<crate::AttachmentMatch>),
    AttachmentResults(crate::AttachmentResults),
    LocalMessageFiles(Option<crate::AttachmentMatch>),
    CompareAttachments(crate::AttachmentComparison),
    LocalAttachmentPreview(crate::LocalAttachmentPreview),
    Threads(Vec<ThreadSummary>),
    Thread(Vec<ThreadNode>),
    ThreadPage(crate::CorrespondencePage),
    UnsubscribeMethod(UnsubscribeMethod),
    UnsubscribeMail(UnsubscribeMethod),
    ExportMessages(Bytes),
    MessageBody(MessageBody),
    ReaderBody(Option<MessageBody>),
    RemoteHtml(Option<String>),
    MessageSource(MessageSource),
    MailOriginals(Vec<crate::MailOriginal>),
    DownloadOriginal(u64),
    ForwardedMessage(Bytes),
    MessageAuthentication(MessageAuthentication),
    SenderLogo(Option<SenderLogo>),
    SenderLogos(Vec<DomainLogo>),
    SiteIcons(Vec<DomainIcon>),
    DkimKey(Option<DkimKeyConfig>),
    Attachment(Bytes),
    IndexedAttachment(Bytes),
    AttachmentGeneration(Option<u64>),
    ValidateAttachments(Vec<bool>),
    BeginAttachmentRetention(u64),
    SetAttachmentRetained,
    AttachmentStorageFull,
    AttachmentRetentionCanceled,
    BeginAttachmentStage(#[debug(skip)] String),
    AppendAttachmentStage,
    FinishAttachmentStage(crate::StagedProbe),
    StagedAttachmentProbe(Option<crate::StagedProbe>),
    StageAttachment(#[debug(skip)] String),
    StagedAttachment(Bytes),
    Search(SearchResult),
    SearchChecked(SearchResult),
    Correspondence(crate::CorrespondencePage),
    CorrespondenceStats(Vec<crate::CorrespondenceStats>),
    MessageSummary(MessageSummary),
    ReplyActivity(crate::ReplyActivity),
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
    ReceiptPending(bool),
    AbuseContact(Option<String>),
    CodeExposure(CodeExposure),
    SubmissionCapabilities(SubmissionCapabilities),
    ReceiptPolicy(ReceiptPolicy),
    MailboxAcl(Vec<AclEntry>),
    MailboxAclRights(AclRights),
    SmimeTrust(SmimeTrust),
    Directories(Vec<Directory>),
    DirectorySearch(Vec<DirectoryEntry>),
    DiscoveredCertificates(Vec<DiscoveredCertificate>),
    DiscoveredKeys(Vec<DiscoveredKey>),
    AutocryptPreference(AutocryptPreference),
    EncryptionRecommendation(EncryptionRecommendation),
    AutocryptSetupCode(#[debug(skip)] String),
    DiscoverOAuth(CustomOAuth),
    Contacts(Vec<Contact>),
    ContactPage(ContactPage),
    ContactTeams(Vec<crate::ContactTeam>),
    ContactsByEmail(Vec<Contact>),
    ContactAccounts(Vec<AccountId>),
    RememberRecipients(bool),
    ForgottenAddresses(Vec<String>),
    Contact(Contact),
    ContactRemovalReview(Vec<Bytes>),
    VcardImportReview(crate::ContactImportReview),
    ContactRosterReview(crate::ContactRosterReview),
    ExportVcard(Bytes),
    CardDav(Option<CardDavSettings>),
    DiscoverCardDav(Option<CardDavSettings>),
    Calendars(Vec<Calendar>),
    CalendarHolds(Vec<crate::CalendarHold>),
    CalendarImportPreview(crate::CalendarImport),
    CalendarRepeatPreview(Vec<crate::CalendarPreviewTime>),
    CalendarSchedule(crate::CalendarSchedule),
    CalendarScheduleNames(Vec<String>),
    CalendarExport(Bytes),
    CalendarShare(Bytes),
    CalendarMeetingReview(Option<crate::CalendarMeetingReview>),
    CalendarOrganizer(Option<IdentityId>),
    CalendarEvents(Vec<CalendarOccurrence>),
    CalendarEvent(Option<Box<CalendarEvent>>),
    CalendarReminder(Option<Box<CalendarOccurrence>>),
    QuotedDraft {
        draft: Draft,
        /// The quote of `draft` without the signature, as
        /// [`EditableDraft::unsigned`](crate::EditableDraft) has it; `None`
        /// when the quote holds none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unsigned: Option<crate::QuotedBody>,
    },
    EditableDraft(Box<crate::EditableDraft>),
    RemoteContentRules(Vec<RemoteContentRule>),
    RevocationCertificate(String),
    JmapAccounts(Vec<JmapAccount>),
    JmapOpenedAccount(Option<String>),
    SharingPrincipals(Vec<SharingPrincipal>),
    KeywordColors(Vec<crate::KeywordColor>),
    SavedSearches(Vec<SavedSearch>),
    Tags(Vec<Tag>),
    ContactGroups(Vec<ContactGroup>),
    ContactGroupReview(crate::ContactGroupReview),
    Keyservers(Vec<Keyserver>),
    KeyPublications(Vec<KeyPublication>),
    Templates(Vec<Template>),
    MergeHistory(Option<crate::MergeHistory>),
    ContactMergeReview(#[debug(skip)] crate::ContactMergeReview),
    TemplateDraft(Draft),
    ReplyReminders(Vec<ReplyReminder>),
    ReplyAudience(crate::ReplyAudience),
    RetentionPolicies(Vec<RetentionPolicy>),
    RetentionPreview {
        count: u32,
        more: bool,
    },
    ExportMailbox(crate::ExportReport),
    ExportAccount(crate::ExportReport),
    ExportArchive(crate::ExportReport),
    ExportMail(crate::ExportReport),
    ExportBackup(crate::BackupExport),
    SettingsEdited(bool),
    MergeSettings(crate::SettingsMerge),
    NewMailSettings(crate::NewMailSettings),
    SenderGroups(Vec<crate::SenderGroup>),
    ScopePage(crate::ScopePage),
    Organizer(crate::OrganizerPage),
    TaskLabels(Vec<String>),
    MessageRecord(crate::MessageRecord),
    ReviewRegister(crate::ReviewRegister),
    TransferMailbox(crate::TransferMailbox),
    RecordArchive(crate::RecordArchive),
    RecordArchiveParts(Vec<crate::RecordArchive>),
    RecordImportPreview(crate::RecordImport),
    LocalMailCoverage(crate::LocalMailCoverage),
    AttachmentCache(crate::AttachmentCache),
    AccountAttachmentCache(crate::AttachmentCache),
    SenderCopies(crate::CorrespondencePage),
    SenderPolicies(crate::SenderPolicies),
    ScreenedSenders(Vec<crate::ScreenedSender>),
    Translate(TranslationResult),
    SystemProxy(crate::SystemProxy),
    DkimPublication(crate::DkimPublication),
    QuotaRoots(Vec<crate::QuotaRoot>),
}

/// A change request. Accepting it returns nothing; its effect arrives as
/// [`Event`]s, to every subscriber, the sender included.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Command {
    RecordAttachmentUse {
        source: crate::AttachmentRef,
    },
    ClearAttachmentHistory {
        account: Option<AccountId>,
    },
    CancelAttachmentRetention {
        operation: u64,
    },
    ReleaseStagedAttachment {
        #[debug(skip)]
        token: String,
    },
    AddAccount(NewAccount),
    /// Sets an account's servers, after signing in with them succeeds; the
    /// account then syncs. `secret` is the password or token the settings'
    /// [`Auth`](crate::Auth) takes, and must be `None` for OAuth 2.0, whose
    /// grant [`Command::Authorize`] obtained first. Also how a changed
    /// password is given. Switching a Microsoft delegate returns
    /// [`FailureKind::Conflict`](crate::FailureKind) when the account still
    /// holds folders or pending changes belonging to the previous mailbox.
    ConfigureAccount {
        id: AccountId,
        settings: ServerSettings,
        #[debug(skip)]
        secret: Option<String>,
    },
    /// Apply a reviewed change of servers. A different account configuration
    /// or set of affected outbox entries returns [`FailureKind::Conflict`](crate::FailureKind).
    ConfigureAccountChecked {
        id: AccountId,
        previous: Box<ServerSettings>,
        settings: ServerSettings,
        #[debug(skip)]
        secret: Option<String>,
        expected: Vec<OutboxId>,
    },
    /// As [`Command::ConfigureAccount`], for settings that open another
    /// mailbox of the same login. `abandon` names the messages of
    /// [`Query::StrandedOutgoing`] the person agreed to lose sight of: they
    /// leave the outbox with the switch, and the server may still send them.
    /// Refused with [`FailureKind::MailboxInUse`](crate::FailureKind) while
    /// anything else waits for the old mailbox.
    OpenMailbox {
        id: AccountId,
        settings: ServerSettings,
        #[debug(skip)]
        secret: Option<String>,
        abandon: Vec<OutboxId>,
    },
    RemoveAccount {
        id: AccountId,
    },
    /// Recheck the reviewed impact under the removal lock. A change returns
    /// [`FailureKind::Conflict`](crate::FailureKind) and leaves the account intact.
    RemoveAccountChecked {
        id: AccountId,
        expected: crate::AccountRemovalImpact,
    },
    /// Keeps what a POP3 account would download out of it, and its local
    /// rules off what already arrived, while its removal is being confirmed,
    /// so that what [`Query::AccountRemovalImpact`] counted stays true;
    /// `hold: false` lets both go on. A request that has to download fails
    /// with [`FailureKind::DownloadsHeld`](crate::FailureKind). Holding any
    /// other account changes nothing. The engine does not store the hold: a
    /// restart releases it.
    HoldDownloads {
        id: AccountId,
        hold: bool,
    },
    /// Changes the account's display name, validated like the one of
    /// [`Command::AddAccount`]; the address stays. Answered with
    /// [`Event::AccountUpdated`].
    UpdateAccount {
        id: AccountId,
        display_name: String,
    },
    /// Sets a custom sync interval (in seconds) for one account, or restores
    /// the engine default when `None`. Answered with [`Event::AccountUpdated`].
    SetAccountSyncInterval {
        id: AccountId,
        interval_secs: Option<u32>,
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
    /// It replaces a sign-in of the account that is still under way.
    Authorize {
        account: AccountId,
        provider: OAuthProvider,
        /// The settings the account is to get with
        /// [`Command::ConfigureAccount`] after the sign-in. What the person is
        /// asked to permit depends on them: Microsoft grants IMAP and Graph
        /// apart. `None` signs in for the settings the account has, or for
        /// the provider's own API while it has none.
        #[serde(default)]
        settings: Option<ServerSettings>,
    },
    /// Hands the engine the redirect URL the provider sent the browser to,
    /// when the client caught it (a custom-scheme redirect, a pasted URL). A
    /// URL that does not belong to the sign-in fails the command and leaves
    /// the sign-in waiting for the right one.
    CompleteAuthorization {
        account: AccountId,
        #[debug(skip)]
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
        /// As for [`Command::Authorize`].
        #[serde(default)]
        settings: Option<ServerSettings>,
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
    /// Linked work on a departing message refuses the command with
    /// [`crate::FailureKind::TransferProtected`]. Work added while the copy
    /// is in flight is kept with the original ([`Event::TransferOriginalsKept`]).
    MoveMessages {
        messages: Vec<MessageId>,
        to: MailboxId,
    },
    /// Puts messages back where a move took them from, within their
    /// account; each must still be in the folder it was moved to. Undoing a
    /// junk action also takes back what the junk filter learned from it. One
    /// message that cannot return keeps none of the others away:
    /// [`Event::MessageMovesUndone`] says what became of each.
    UndoMessageMoves {
        moves: Vec<crate::MessageMove>,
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
    /// Add a version or explicitly record an individual decision.
    SaveMailReview {
        expected: Box<crate::ReviewRegister>,
        change: crate::ReviewEdit,
    },
    /// Keep private notes, task state and receipt details on this device.
    /// Reject stale edits instead of overwriting a change from another window.
    SetMessageRecord {
        message: MessageId,
        expected: Box<crate::MessageRecord>,
        record: Box<crate::MessageRecord>,
    },
    /// Save edited follow-up versions after choosing a primary or dropping
    /// alternatives. Each retained task names its original position (zero
    /// for the former primary), always relative to this exact snapshot.
    SaveTaskVersions {
        message: MessageId,
        #[debug(skip)]
        expected: Box<crate::MessageRecord>,
        #[debug(skip)]
        record: Box<crate::MessageRecord>,
        origins: Vec<u32>,
    },
    /// Apply or undo a local follow-up on one reviewed message. Recheck
    /// its account, folder, private record and inherited dates atomically.
    SetSelectedTask {
        expected: Box<crate::OrganizerItem>,
        task: Option<crate::MailTask>,
        /// Only for a first follow-up opened directly on a draft, spam
        /// or trash message. A normal selection never has this exception.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hidden_folder: Option<crate::MailboxRole>,
    },
    /// Update only the reviewed open actions in a single account. Reject
    /// the entire selection if any of the source records changed.
    ChangeTaskSteps {
        account: AccountId,
        selections: Vec<crate::TaskStepSelection>,
        change: crate::TaskStepChange,
    },
    ImportRecords {
        data: Bytes,
        expected: crate::RecordImport,
    },
    /// Evict unpinned decoded parts. Raw messages and saved files are unchanged.
    ClearAttachmentCache,
    /// Recheck the reviewed byte counts under the same lock as eviction.
    ClearAttachmentCacheChecked {
        account: Option<AccountId>,
        expected: crate::AttachmentCache,
    },
    /// Pins messages, or unpins them. Kept on this device only: it survives
    /// restarts and follows a message to another folder. Announced with
    /// [`Event::MessagesUpserted`].
    SetPinned {
        messages: Vec<MessageId>,
        pinned: bool,
    },
    /// Sets messages aside: they leave their folder and every view but
    /// [`MailView::SetAside`](crate::MailView::SetAside) and
    /// [`MailView::Everything`](crate::MailView::Everything) until taken
    /// back. Kept like a pin. Announced with [`Event::MessagesUpserted`]
    /// and, when an unread count moved, [`Event::MailboxesChanged`].
    SetAside {
        messages: Vec<MessageId>,
        aside: bool,
    },
    /// Mutes conversations, or ends that: mail that arrives in a muted one
    /// is not announced with [`Event::NewMail`]. Its read state is left
    /// alone. A conversation that merges with a muted one is muted.
    MuteThreads {
        threads: Vec<ThreadId>,
        muted: bool,
    },
    /// Switches the screening of strangers. While on, mail that arrives in
    /// an inbox from a sender who is in no address book, whom the person
    /// never wrote to, who had not written before the switch and who was
    /// not accepted is held ([`Screening::Held`](crate::Screening)) and not
    /// announced as new. Mail that is there already stays. Switching it off
    /// releases every held message. Answered with
    /// [`Event::SenderPoliciesChanged`].
    SetSenderScreening {
        enabled: bool,
    },
    /// Decides about senders. Accepting one releases its held mail.
    /// Blocking one moves its held mail and what arrives from now on to the
    /// account's junk folder, without teaching the junk filter, or only out
    /// of the inbox when the account has none. An address of the person's
    /// own cannot be blocked: that refuses the whole command. Answered with
    /// [`Event::SenderPoliciesChanged`].
    DecideSenders {
        senders: Vec<String>,
        decision: crate::SenderDecision,
    },
    /// Takes back what was decided about senders. Answered with
    /// [`Event::SenderPoliciesChanged`].
    ForgetSenders {
        senders: Vec<String>,
    },
    /// Asks again for the attachments of messages whose server refused to
    /// describe them, optionally of one account. Scans skip those otherwise.
    /// Answered with [`Event::AttachmentIndexChanged`] when there are any;
    /// [`Query::RefreshAttachmentIndex`] then does the asking.
    RetryAttachments {
        account: Option<AccountId>,
    },
    /// Forgets the files found in old mail that is only on the servers, and
    /// how far it was looked through.
    ClearAttachmentArchive {
        account: Option<AccountId>,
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
    /// Makes a folder. With a `role` the folder is a special one (Sent,
    /// Archive, …) and the account's server is asked to give it that role:
    /// only a JMAP server can, any other refuses with
    /// [`FailureKind::Unsupported`](crate::FailureKind); a role the account
    /// already has in another folder is refused with
    /// [`FailureKind::Conflict`](crate::FailureKind).
    CreateMailbox {
        account: AccountId,
        parent: Option<MailboxId>,
        name: String,
        #[serde(default)]
        role: Option<MailboxRole>,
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
    /// Marks every message of `scope` read.
    ///
    /// A folder ([`MessageScope::Mailbox`]), and each folder of a role
    /// ([`MessageScope::Role`], every account's inbox), is marked here at
    /// once and on the server as one queued operation per folder, so it also
    /// reaches messages never downloaded here and survives being offline.
    /// Mail that reached the server after this command was issued stays
    /// unread. Across a role, folders the account may only read are passed
    /// over.
    ///
    /// A view across folders ([`MessageScope::Gmail`], [`MessageScope::View`])
    /// marks the unread messages of it stored here, as
    /// [`SetFlags`](Self::SetFlags) would, passing over the messages of
    /// read-only folders.
    MarkAllRead {
        scope: MessageScope,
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
    /// Compare the exact set of replies again under the queue insertion lock.
    SendReviewedReply {
        draft: Draft,
        replaces: Option<MessageId>,
        timing: crate::ReplyTiming,
        reviewed: Box<crate::ReplyActivity>,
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
    /// Claims a local entry for editing. Only succeeds once removed, and
    /// only when no recipient can have received it. A server-held entry must
    /// first be returned by [`Self::ReturnHeldOutgoing`].
    TakeBackOutgoing {
        id: OutboxId,
    },
    /// Requests the return of this composition from its server. Success
    /// means requested only. Once [`crate::OutboxState::Returned`] appears,
    /// the local copy can be claimed with [`Self::TakeBackOutgoing`].
    ReturnHeldOutgoing {
        id: OutboxId,
        account: AccountId,
        compose: crate::ComposeId,
    },
    /// Ends the undo window of every send this device holds, which then goes
    /// out now: for an app about to be suspended. Scheduled sends, those a
    /// server holds and those waiting for a rate limit stay as they are.
    EndUndoWindows,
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
    /// Checks the selected method against the original source. A confirmed
    /// mail alternative must match every recipient and field, even when
    /// one-click is available. A POST always requires a fresh signature check.
    UnsubscribeConfirmed {
        id: MessageId,
        method: UnsubscribeMethod,
    },
    /// One confirmed list in a batch. Verify one-click again and submit
    /// only for this exact latest issue, with no previous request in the
    /// group. Manual retries from the reader use UnsubscribeConfirmed.
    UnsubscribeListOnce {
        message: MessageId,
        expected: crate::SubscriptionKey,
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
        #[debug(skip)]
        passphrase: String,
    },
    LockKey {
        id: KeyId,
    },
    /// Stores a Sieve script on the account's ManageSieve server; makes it
    /// the active one when `script.active`, and otherwise leaves which one
    /// is active as it was.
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
    /// Imports the certificate the directories hold for `address`
    /// ([`Query::DiscoverCertificates`] lists them): looks the address up
    /// again and keeps only the one with `fingerprint`, so mail to it can be
    /// encrypted. Answered with [`Event::KeysChanged`]. Refused when the
    /// directories no longer return it.
    ImportDiscoveredCertificate {
        address: String,
        fingerprint: String,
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
        #[debug(skip)]
        setup_code: String,
    },
    /// Opens the Autocrypt Setup Message `message` with `setup_code` and
    /// keeps the secret key it carries for the message's account. Answered
    /// with [`Event::KeysChanged`]. A wrong code is
    /// [`FailureKind::InvalidInput`](crate::FailureKind).
    ImportAutocryptSetupMessage {
        message: MessageId,
        #[debug(skip)]
        setup_code: String,
    },
    /// Adds a contact. With `account`, the contact is created in that
    /// account's first CardDAV address book at the next sync of its
    /// contacts; the account must have a CardDAV server. At least one
    /// address or a name is needed. With `group`, the contact joins that
    /// group at once; a synced group takes only a contact of its own
    /// account, which goes to the group's address book. Answered with
    /// [`Event::ContactsChanged`].
    AddContact {
        fields: ContactFields,
        #[serde(default)]
        account: Option<AccountId>,
        #[serde(default)]
        group: Option<ContactId>,
    },
    /// Replaces a contact's fields, and saves it if it was collected. A
    /// synced contact is uploaded at the next sync of its contacts.
    /// Answered with [`Event::ContactsChanged`].
    UpdateContact {
        id: ContactId,
        fields: ContactFields,
    },
    /// Edits a contact only if the original still matches its current
    /// editable fields and identity. Usage statistics do not affect the
    /// check. A changed or removed contact returns [`crate::FailureKind::Conflict`].
    EditContactChecked {
        original: Box<Contact>,
        fields: Box<ContactFields>,
    },
    /// Removes a contact only if the original still matches its current
    /// editable fields and identity. A changed or removed contact returns
    /// [`crate::FailureKind::Conflict`].
    RemoveContactChecked {
        original: Box<Contact>,
    },
    /// Removes a contact. A synced contact is removed from its server at
    /// the next sync of its contacts. Answered with
    /// [`Event::ContactsChanged`].
    RemoveContact {
        id: ContactId,
    },
    /// Removes several contacts at once, as [`Command::RemoveContact`] does
    /// each. A contact that is already gone is skipped. Answered with one
    /// [`Event::ContactsChanged`] when any was removed.
    RemoveContacts {
        ids: Vec<ContactId>,
    },
    /// Checks every original before removing any. Changed or missing cards
    /// are a conflict. Usage statistics alone do not invalidate the review.
    RemoveContactsChecked {
        people: Vec<crate::ContactSummary>,
        /// From [`Query::ContactRemovalReview`] for this same set of contacts.
        expected: Vec<Bytes>,
    },
    /// Enable or disable collecting contacts from mail history. Retains existing records.
    SetRememberRecipients {
        enabled: bool,
    },
    /// Lets mail collect `addresses` again, and collects them from the mail
    /// on this device. Followed by [`Event::ContactsChanged`].
    RestoreForgottenAddresses {
        addresses: Vec<String>,
    },
    /// Imports the contacts of vCard text (versions 2.1, 3.0 and 4.0, one
    /// card or many). A matching `UID` updates a local card only, never
    /// an account's synced contact. A card with `KIND:group` (or Apple's
    /// `X-ADDRESSBOOKSERVER-KIND:group`) becomes a contact group. A card
    /// without a `UID` gets one made from what it says: importing it again
    /// changes nothing, and keeps what was edited here since. Answered with
    /// [`Event::ContactsChanged`], then
    /// [`Event::ContactsImported`]; a text that
    /// holds no card is refused with
    /// [`FailureKind::InvalidInput`](crate::FailureKind).
    ImportVcard {
        data: Bytes,
    },
    /// Import exactly the reviewed file. A changed local match invalidates
    /// the review before the first write. When `replace_existing` is false
    /// only new cards and groups are added.
    ImportVcardChecked {
        data: Bytes,
        expected: Bytes,
        replace_existing: bool,
    },
    /// Commit the exact preview in one local transaction. Replacing work
    /// details requires per-row approval independent of filling empty fields.
    ImportContactRoster {
        #[debug(skip)]
        rows: Vec<crate::ContactRosterRow>,
        expected: Bytes,
        fill_empty: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        replace_rows: Vec<usize>,
    },
    /// Keeps the account's CardDAV server, or forgets it with `None` (the
    /// contacts synced from it go too). `password` is kept in the secret
    /// store as the server's own password; `None` keeps the one held while
    /// the URL stays on the same server (scheme, host and port) and forgets
    /// it otherwise. An account without one signs in with its mail
    /// credentials. Waits for a sync under way. Answered with
    /// [`Event::CardDavChanged`]; the first sync follows with the account's
    /// next round, or [`Command::SyncContacts`].
    SetCardDav {
        account: AccountId,
        settings: Option<CardDavSettings>,
        #[serde(default)]
        #[debug(skip)]
        password: Option<String>,
    },
    /// Syncs the account's address books now: uploads what changed here,
    /// then reads what changed on the server. Blocks on the server.
    /// Answered with [`Event::ContactsChanged`]. Conflicts leave the
    /// server's version, preserve local edits in a recovery copy, and
    /// cancel conflicting removals. The command also reports
    /// [`crate::FailureKind::Conflict`] when a conflict was resolved.
    SyncContacts {
        account: AccountId,
    },
    /// Creates a calendar (`id` is `None`) or changes one. An invitation
    /// calendar changes only `enabled`.
    SaveCalendar {
        #[serde(default)]
        id: Option<CalendarId>,
        name: String,
        color: KeywordHue,
        enabled: bool,
    },
    /// Removes a local calendar and its events. The last local calendar and
    /// invitation calendars stay; refusing the rest.
    DeleteCalendar {
        id: CalendarId,
    },
    /// Queue one reviewed REQUEST or CANCEL. The calendar changes only
    /// once submission to all recipients is confirmed.
    ReviseCalendarMeeting {
        expected: Box<crate::CalendarMeetingReview>,
        #[debug(skip)]
        change: crate::CalendarMeetingChange,
    },
    /// Reserve alternatives locally, without sending or adding calendar events.
    /// Recheck in the same viewer zone as CalendarEvents.
    HoldCalendarTimes {
        hold: Box<crate::CalendarHold>,
        zone: String,
    },
    /// Retain just the selected opening after a fresh availability check.
    /// Use the same viewer zone as CalendarEvents.
    ChooseCalendarTime {
        expected: Box<crate::CalendarHold>,
        start: i64,
        zone: String,
    },
    ReleaseCalendarTimes {
        expected: Box<crate::CalendarHold>,
    },
    /// Commit only reviewed UIDs from this file. Missing events stay put.
    ApplyCalendarSchedule {
        calendar: CalendarId,
        source: crate::ScheduleSource,
        data: Bytes,
        revision: String,
        #[debug(skip)]
        selected: Vec<String>,
    },
    /// Adds new UIDs to a writable local calendar in one transaction.
    /// A changed preview refuses the write. Existing events are never replaced.
    ImportCalendar {
        calendar: CalendarId,
        data: Bytes,
        expected: crate::CalendarImport,
    },
    /// Creates an event (`id` is `None`) or replaces the one `id` names.
    /// Answered with [`Event::CalendarEventsChanged`].
    SaveCalendarEvent {
        draft: CalendarEventDraft,
    },
    /// Answers the invitation seen in a calendar. The engine checks the
    /// occurrence again in its display zone before queueing any mail.
    /// A moved occurrence keeps its original recurrence ID.
    RespondToCalendarInvitation {
        occurrence: Box<CalendarOccurrence>,
        zone: Option<String>,
        scope: crate::CalendarReplyScope,
        response: InvitationResponse,
    },
    /// Removes an event, or one instance of a recurring event when
    /// `recurrence_id` names it. Of a series in an invitation calendar only
    /// all of it goes; an event deleted there comes back with a later version
    /// of the invitation. Answered with [`Event::CalendarEventsChanged`].
    DeleteCalendarEvent {
        id: CalendarEventId,
        #[serde(default)]
        recurrence_id: Option<EventTime>,
    },
    /// Restores the latest whole local event deleted in this engine during
    /// the short Undo window. A replacement with the same UID wins.
    UndoCalendarDeletion {
        calendar: CalendarId,
        id: CalendarEventId,
        uid: String,
    },
    /// Announce this one reminder again in 5, 10 or 30 minutes, before
    /// the occurrence ends. The event and its other reminders stay intact.
    SnoozeCalendarReminder {
        #[debug(skip)]
        token: String,
        minutes: u32,
    },
    /// Sets the limits of a quota root of an IMAP account (`SETQUOTA`,
    /// RFC 9208): each resource in `limits` gets its limit, and a resource
    /// the list leaves out loses the one it had. A limit on a resource
    /// [`QuotaResource`](crate::QuotaResource) has no name for stays as it
    /// is; when the server does not tell which there are, nothing changes
    /// and the command fails. The roots are those of [`Query::QuotaRoots`].
    /// Needs a server with QUOTA and the right to administer it; a refusal
    /// comes back as the failure. The server changes it at once; nothing is
    /// queued, so the account must be reachable. Ask [`Query::QuotaRoots`]
    /// again for the new figures.
    SetQuota {
        account: AccountId,
        root: String,
        limits: Vec<QuotaLimit>,
    },
    /// Reports messages as phishing: like [`Command::MarkJunk`] with
    /// `junk`, they go to the junk folder, and they also get `$Phishing`
    /// (RFC 5788), so that clients warn about them. [`Command::MarkJunk`]
    /// with `junk` false takes the mark back along with `$Junk`.
    ReportPhishing {
        messages: Vec<MessageId>,
    },
    /// Lets the messages of a sender, or of every sender at a domain, load
    /// their remote content: [`MessageBody::safe_html`] keeps it from then
    /// on. Answered with [`Event::RemoteContentRulesChanged`]. An address
    /// or domain that is not one is refused with
    /// [`FailureKind::InvalidInput`](crate::FailureKind).
    AllowRemoteContent {
        rule: RemoteContentRule,
    },
    /// Takes a rule back. Answered with
    /// [`Event::RemoteContentRulesChanged`]; a rule that was not there
    /// changes nothing.
    RevokeRemoteContent {
        rule: RemoteContentRule,
    },
    /// Reports a message to the party that can act on it, as an abuse
    /// report (RFC 5965): a `multipart/report` with a
    /// `message/feedback-report` and the message itself, sent through the
    /// message's account like any other mail. Without `to` the report goes
    /// to the address the message's `X-Report-Abuse`, `Abuse-Reports-To` or
    /// `List-Abuse` field names; a message with none is refused with
    /// [`FailureKind::InvalidInput`](crate::FailureKind).
    ReportAbuse {
        message: MessageId,
        kind: AbuseKind,
        #[serde(default)]
        to: Option<EmailAddress>,
        /// A line of explanation for the human reader of the report.
        #[serde(default)]
        comment: Option<String>,
    },
    /// Revokes an OpenPGP key of the person's own: signs a revocation with
    /// its secret part and keeps it in the key. A revoked key signs and
    /// encrypts no more, and a copy of its revocation certificate
    /// ([`Query::RevocationCertificate`]) tells others. The key must be
    /// unlocked when it is protected by a passphrase. Answered with
    /// [`Event::KeysChanged`].
    RevokeKey {
        id: KeyId,
        reason: KeyRevocationReason,
        /// What readers of the revocation are told; may be empty.
        #[serde(default)]
        description: String,
    },
    /// Sets when an OpenPGP key of the person's own expires: `expires_in_days`
    /// from now, or never with `None`. This extends a key that expired or
    /// is about to as well as shortens one. The key must be unlocked when
    /// it is protected by a passphrase. Answered with
    /// [`Event::KeysChanged`].
    SetKeyExpiry {
        id: KeyId,
        expires_in_days: Option<u32>,
    },
    /// Protects the secret part of a key of the person's own with `new`,
    /// or with `None` takes the protection off. `current` opens a key that
    /// is protected now. The key is locked afterwards: a protected one needs
    /// [`Command::UnlockKey`] again. Answered with [`Event::KeysChanged`].
    ChangeKeyPassphrase {
        id: KeyId,
        #[serde(default)]
        #[debug(skip)]
        current: Option<String>,
        #[serde(default)]
        #[debug(skip)]
        new: Option<String>,
    },
    /// Moves messages to Outlook's Focused tab (`true`) or Other tab
    /// (`false`) on the server, at once; the change comes back as
    /// [`Event::MessagesUpserted`]. Messages of an account without Focused
    /// Inbox are refused with [`FailureKind::Unsupported`](crate::FailureKind).
    SetFocused {
        messages: Vec<MessageId>,
        focused: bool,
    },
    /// Gives a keyword (an Outlook category) a color on the server, making
    /// the keyword when the server does not list it yet. A server without
    /// keyword colors is refused with
    /// [`FailureKind::Unsupported`](crate::FailureKind).
    SetKeywordColor {
        account: AccountId,
        keyword: String,
        color: crate::KeywordHue,
    },
    /// Keeps a search under `name` (trimmed, not empty, unique regardless of
    /// case); its cursor is dropped. Answered with
    /// [`Event::SavedSearchesChanged`]; a name already taken is refused with
    /// [`FailureKind::Conflict`](crate::FailureKind).
    AddSavedSearch {
        name: String,
        search: Search,
    },
    /// Replaces the name and the search of a saved search, as
    /// [`Command::AddSavedSearch`] checks them. Answered with
    /// [`Event::SavedSearchesChanged`].
    UpdateSavedSearch {
        id: SavedSearchId,
        name: String,
        search: Search,
    },
    /// Forgets a saved search. Answered with
    /// [`Event::SavedSearchesChanged`].
    RemoveSavedSearch {
        id: SavedSearchId,
    },
    /// Makes a tag named `name` (trimmed, not empty, unique regardless of
    /// case; a name already taken is refused with
    /// [`FailureKind::Conflict`](crate::FailureKind)). Answered with
    /// [`Event::TagsChanged`].
    AddTag {
        name: String,
        color: KeywordHue,
    },
    /// Renames or recolors a tag, as [`Command::AddTag`] checks the name.
    /// The messages that carry it keep it; where the server holds the old
    /// name, the new one replaces it at the next sync. Answered with
    /// [`Event::TagsChanged`].
    UpdateTag {
        id: TagId,
        name: String,
        color: KeywordHue,
    },
    /// Forgets a tag and takes it off every message, here and, where the
    /// server holds its name, there at the next sync. Answered with
    /// [`Event::TagsChanged`], then [`Event::MessagesUpserted`] for the
    /// messages that carried it.
    RemoveTag {
        id: TagId,
    },
    /// Puts the tags of `add` on messages and takes those of `remove` off
    /// (removal wins), here at once and, where the server can hold a tag's
    /// name (see [`Tag`]), there at the next sync. Unknown tags are refused
    /// with [`FailureKind::NotFound`](crate::FailureKind). Answered with
    /// [`Event::MessagesUpserted`].
    SetTags {
        messages: Vec<MessageId>,
        add: Vec<TagId>,
        remove: Vec<TagId>,
    },
    /// Adds a contact group named `name` (empty names are refused) holding
    /// `members`. With `account`, the group is created as a card of its own
    /// in that account's first CardDAV address book at the next sync of its
    /// contacts; the account must have a CardDAV server. Answered with
    /// [`Event::ContactsChanged`].
    AddContactGroup {
        name: String,
        #[serde(default)]
        members: Vec<ContactId>,
        #[serde(default)]
        account: Option<AccountId>,
    },
    /// Create one local group from exactly these reviewed saved contacts.
    /// Refuse a changed, missing or ambiguous member and an existing local
    /// group of the same name. Answered with [`Event::ContactsChanged`].
    CreateContactGroupChecked {
        name: String,
        #[debug(skip)]
        people: Vec<crate::ContactSummary>,
    },
    /// Apply only explicitly chosen changes from [`Query::ContactGroupReview`].
    /// The same group and team must still match the review. This only edits
    /// one local group and publishes [`Event::ContactsChanged`].
    ApplyContactGroupReview {
        id: ContactId,
        #[debug(skip)]
        scope: crate::ContactScope,
        #[debug(skip)]
        expected: Bytes,
        add: Vec<ContactId>,
        remove: Vec<ContactId>,
    },
    /// Renames a contact group. Answered with [`Event::ContactsChanged`].
    RenameContactGroup {
        id: ContactId,
        name: String,
    },
    /// Puts contacts into a group; those already in it stay. Answered with
    /// [`Event::ContactsChanged`].
    AddContactGroupMembers {
        id: ContactId,
        members: Vec<ContactId>,
    },
    /// Takes contacts out of a group; the contacts themselves stay. Answered
    /// with [`Event::ContactsChanged`].
    RemoveContactGroupMembers {
        id: ContactId,
        members: Vec<ContactId>,
    },
    /// Removes a group, not its members. A synced group's card is removed
    /// from its server at the next sync of its contacts. Answered with
    /// [`Event::ContactsChanged`].
    RemoveContactGroup {
        id: ContactId,
    },
    /// Replaces the keyserver list [`Query::DiscoverKeys`] asks in order
    /// after the Web Key Directory, and [`Command::PublishKey`] chooses
    /// from. An empty list asks no keyserver. A URL that is not `https`, or
    /// that has a path, a query or userinfo, or that appears twice, is
    /// refused with [`FailureKind::InvalidInput`](crate::FailureKind).
    /// Answered with [`Event::KeyserversChanged`].
    SetKeyservers {
        servers: Vec<Keyserver>,
    },
    /// Publishes the public part of a key of the person's own, and never
    /// anything else. The key must have a secret part, belong to an account
    /// and name that account's address (or one of its identities'); the
    /// scheme must be OpenPGP.
    ///
    /// - [`KeyPublishTarget::Keyserver`]: a verifying keyserver is sent the
    ///   key, then asked to mail each of the key's addresses that belong to
    ///   the person's accounts; the server's token and each address's status
    ///   come back in the publication ([`KeyPublicationState::Uploaded`](crate::KeyPublicationState::Uploaded)).
    ///   An HKP server is sent the key with `pks/add`
    ///   ([`KeyPublicationState::Submitted`](crate::KeyPublicationState::Submitted)).
    /// - [`KeyPublishTarget::WebKeyDirectory`]: the key is mailed, through
    ///   the address's account like any other mail and encrypted to the
    ///   provider's key, to the submission address the domain's directory
    ///   names. The provider's confirmation request is answered when the
    ///   person opens it.
    ///
    /// Answered with [`Event::KeyPublicationsChanged`]. A key that is not
    /// the person's own, a server that cannot be reached or refuses it, and
    /// a provider without a submission address are refused.
    PublishKey {
        key: KeyId,
        target: KeyPublishTarget,
    },
    /// Keeps a template under `name` (trimmed, not empty, unique regardless
    /// of case). Only attachments that hold their bytes are accepted.
    /// Answered with [`Event::TemplatesChanged`]; a name already taken is
    /// refused with [`FailureKind::Conflict`](crate::FailureKind).
    AddTemplate {
        name: String,
        draft: TemplateDraft,
    },
    /// Replaces the name and the content of a template, as
    /// [`Command::AddTemplate`] checks them. Answered with
    /// [`Event::TemplatesChanged`].
    UpdateTemplate {
        id: TemplateId,
        name: String,
        draft: TemplateDraft,
    },
    /// Forgets a template. Answered with [`Event::TemplatesChanged`].
    RemoveTemplate {
        id: TemplateId,
    },
    /// Record or undo a manual confirmation using the value last reviewed.
    ConfirmMergeDelivery {
        account: AccountId,
        id: OutboxId,
        previous: Option<i64>,
        confirmed: bool,
    },
    /// Sends a template to many people, one message each: for every row the
    /// template's subject and bodies are filled with the row's values, and
    /// the message goes to the row's address alone (the template's own
    /// recipients are not used). Each message is queued in the outbox as
    /// [`Command::SendMessage`] queues one, and the rows are queued in
    /// order; a row the engine refuses stops the merge there and leaves the
    /// messages queued before it, which [`Command::CancelOutgoing`] takes
    /// back. The request is checked as a whole first: an unknown template,
    /// no rows, too many rows or an address that is no address queues
    /// nothing.
    SendMerge {
        request: MergeRequest,
        /// Fresh random bytes for this attempt, never addresses, credentials
        /// or mail data. If supplied, expect [`Event::MergeQueued`] even on
        /// refusal. Its absence is not evidence that nothing was queued.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[debug(skip)]
        receipt: Option<Bytes>,
    },
    /// Like [`Command::SendMerge`] with a mandatory contact-list review.
    /// Separate so an older server cannot silently discard the checks.
    SendContactMerge {
        #[debug(skip)]
        request: MergeRequest,
        #[debug(skip)]
        selection: Box<crate::ContactMergeSelection>,
        /// As in [`Command::SendMerge`]. Must be [`MergeRequest::RECEIPT_BYTES`] long.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[debug(skip)]
        receipt: Option<Bytes>,
    },
    /// Asks to be reminded to follow up on a sent message when `due` (Unix
    /// seconds, in the future) passes without an answer from anyone else in
    /// its conversation; setting it again replaces the reminder. Only a
    /// message in a Sent folder is accepted. Answered with
    /// [`Event::ReplyRemindersChanged`] and the message's new
    /// [`follow_up`](MessageSummary::follow_up); when the time comes,
    /// [`Event::FollowUpNeeded`].
    SetReplyReminder {
        message: MessageId,
        due: i64,
    },
    /// Set or explicitly replace the reviewed audience. An empty list
    /// restores the ordinary any-reply mode.
    SetReplyAudience {
        expected: Box<crate::ReplyAudience>,
        due: i64,
        #[debug(skip)]
        required: Vec<String>,
    },
    /// Takes back a reminder, and the follow-up date it set. Refused when
    /// the message has no reminder. Answered with
    /// [`Event::ReplyRemindersChanged`].
    CancelReplyReminder {
        message: MessageId,
    },
    /// Keeps a folder tidy with a policy (replacing the folder's earlier
    /// one); the engine applies it from now on, and at once. Refused when
    /// the folder cannot be kept that way: the policy's target folder is
    /// missing, or is the folder itself. Answered with
    /// [`Event::RetentionChanged`].
    SetRetention {
        policy: RetentionPolicy,
    },
    /// Takes a folder's policy back; refused when it has none. Answered
    /// with [`Event::RetentionChanged`].
    RemoveRetention {
        mailbox: MailboxId,
    },
    /// Imports the messages of the Maildir at `path` (its `cur` and `new`
    /// directories) into `mailbox`, as [`Command::ImportMessages`] imports a
    /// file: stored at once, queued for the server in batches, no
    /// [`Event::NewMail`]. The flags come from the letters after `:2,` in
    /// each name of `cur`; a message in `new` is unread. A message over the
    /// engine's size limit refuses the import. Refused with
    /// [`FailureKind::Unsupported`](crate::FailureKind) by a host that cannot
    /// read files.
    ImportMaildir {
        mailbox: MailboxId,
        path: String,
    },
    /// Imports a Maildir++ tree: the Maildir at `path` itself into the
    /// account's inbox, and each `.Parent.Child` Maildir below it into the
    /// folder of that path, made when the account lacks it.
    ImportMaildirTree {
        account: AccountId,
        path: String,
    },
    /// Re-read one partially imported source. Only the original positions
    /// and local copies in its [`ImportReport`](crate::ImportReport) are
    /// eligible for an additional byte-for-byte check without a Message-ID.
    RetryMailImport {
        source: crate::MailImportSource,
        checks: Vec<crate::ImportCheck>,
    },
    /// Import one source and echo the caller's fresh 16-byte request id
    /// in [`Event::MailImported`]. Never reuse it for another file or a
    /// retry. Omitting checks performs an ordinary import. Only an explicit
    /// retry supplies the prior attempt's checks for this source.
    ImportMailTracked {
        request: Bytes,
        source: crate::MailImportSource,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<crate::ImportCheck>,
    },
    /// Stops the export writing to `path` ([`Query::ExportMail`],
    /// [`Query::ExportArchive`], [`Query::ExportMailbox`] or [`Query::ExportAccount`]).
    /// The query then fails. Without effect when none runs.
    StopExport {
        path: String,
    },
    /// Restores the settings of a backup ([`Query::ExportBackup`]). Accounts
    /// are matched by address: one the engine lacks is made, with its server
    /// settings and no credentials; one it has keeps its server settings,
    /// name and credentials and only gains what it lacks (identities by
    /// address, rules and automatic reply when it has none). Contacts, saved
    /// searches (by name), keys, trust, proxy and new mail settings are
    /// added the same way, never removed. A backup of a higher format version
    /// is refused with [`FailureKind::Unsupported`](crate::FailureKind).
    /// `secret_key_passphrase` opens the backup's secret keys; one that does
    /// not is refused with
    /// [`FailureKind::WrongPassphrase`](crate::FailureKind) before anything
    /// is restored. Answered with [`Event::BackupRestored`] besides the
    /// events of each change, also when it stops midway: the command is then
    /// answered `Ok`, and the report says what was done and why it stopped.
    RestoreBackup {
        data: Bytes,
        #[serde(default)]
        #[debug(skip)]
        secret_key_passphrase: Option<String>,
    },
    /// As [`Command::RestoreBackup`], with a fresh 16-byte request id echoed
    /// in [`Event::BackupRestored`], including a restore that stops midway.
    RestoreBackupTracked {
        request: Bytes,
        data: Bytes,
        #[serde(default)]
        #[debug(skip)]
        secret_key_passphrase: Option<String>,
    },
    /// Brings this device up to `data`, the shared copy as
    /// [`Query::MergeSettings`] made it, with the same `state` and
    /// `left_out`. An account's server settings are never changed and no
    /// account is removed; one that is not here is made only when `add`
    /// names it, without credentials. Tags and keys are added, never
    /// removed, and a proxy is only set where there is none. Answered with
    /// [`Event::SettingsApplied`] besides the events of each change.
    ApplySettings {
        data: Bytes,
        state: Option<Bytes>,
        #[serde(default)]
        left_out: Vec<EmailAddress>,
        #[serde(default)]
        add: Vec<EmailAddress>,
    },
    /// Decides whether new mail in a folder is announced
    /// ([`Event::NewMail`]); `None` goes back to the default, which announces
    /// an inbox's and no other folder's. Answered with
    /// [`Event::NewMailSettingsChanged`].
    SetMailboxNotify {
        mailbox: MailboxId,
        notify: Option<bool>,
    },
    /// Replaces the list of senders whose new mail [`Event::NewMail`]
    /// marks. Answered with [`Event::NewMailSettingsChanged`].
    SetVipSenders {
        addresses: Vec<EmailAddress>,
    },
    /// Learns the brand logo of the message's author domain from the
    /// message, reading its source when it is not stored, unless the domain
    /// was checked lately or the message is junk. Answered with
    /// [`Event::SenderLogoChanged`] when what the domain shows changed.
    CheckSenderLogo {
        message: MessageId,
    },
    /// Queues the website icon of a sender domain (the domain of a `From`
    /// address), fetched from the domain's own site or its parent's unless
    /// it was looked for lately, and returns at once. A changed icon comes
    /// as [`Event::SiteIconChanged`].
    FetchSiteIcon {
        domain: String,
    },
    /// Whether the engine fetches the website icons of the domains that
    /// send newly arrived mail, as it arrives. Off until set; not kept.
    SetSiteIcons {
        enabled: bool,
    },
    /// Ends the sign-in of the account that [`Command::Authorize`] or
    /// [`Command::AuthorizeWithDeviceCode`] began, wherever it has got to:
    /// whatever the person approves after this returns, the account keeps the
    /// grant it had. Announces nothing, and does nothing without a sign-in.
    CancelAuthorization {
        account: AccountId,
    },
}

impl Event {
    pub fn attachment_change(&self) -> Option<crate::AttachmentChange> {
        match self {
            Self::AttachmentIndexChanged => Some(crate::AttachmentChange::Catalog),
            Self::AttachmentUsageChanged => Some(crate::AttachmentChange::Results),
            Self::AttachmentChanged { change } => Some(*change),
            _ => None,
        }
    }
}

/// A change to the engine's state, in the order the engine applied it.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    /// The visible attachment sources have changed and may need scanning.
    AttachmentIndexChanged,
    /// Legacy combined notification for retention and history.
    AttachmentUsageChanged,
    AttachmentChanged {
        change: crate::AttachmentChange,
    },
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
    /// These messages acquired linked work during a cross-account move.
    /// The destination has the copies, and these originals were retained.
    TransferOriginalsKept {
        ids: Vec<MessageId>,
    },
    SyncStateChanged(AccountSync),
    /// Messages that newly arrived in a folder that announces new mail (an
    /// inbox, unless [`Command::SetMailboxNotify`] says otherwise, and any
    /// other folder it names, which is where a rule that files mail
    /// elsewhere delivers it), during a sync or from a push, or whose
    /// [snooze](Command::Snooze) ended. Not sent for the first sync
    /// of a mailbox, for older mail fetched on request, for messages this
    /// client moved, saved or imported itself, or for messages the server
    /// already flags as read. Each message is also announced by
    /// [`Event::MessagesUpserted`], which comes first. A snooze that ends
    /// announces its messages whatever folder they are in. Nor is it sent
    /// for mail in a [muted](Command::MuteThreads) conversation or from a
    /// sender who is screened or blocked.
    NewMail {
        account: AccountId,
        messages: Vec<MessageId>,
        /// The messages from a sender of [`Command::SetVipSenders`]; they
        /// are among `messages` too.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        vip: Vec<MessageId>,
        /// The messages a person seems to have written: those of
        /// [`MailCategory::Primary`](crate::MailCategory::Primary), whatever
        /// folder they are in. They are among `messages` too, and do not
        /// depend on `vip`: a message can be in both lists.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        personal: Vec<MessageId>,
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
    /// What became of each message of a [`Command::UndoMessageMoves`], in
    /// the order it named them: published exactly once by each that is
    /// answered `Ok`, after the events of its changes and before the answer.
    MessageMovesUndone(Vec<crate::UndoneMove>),
    /// The account's whole identity list, replacing what was known of it.
    IdentitiesChanged {
        account: AccountId,
        identities: Vec<Identity>,
    },
    /// The whole outbox, replacing what was known of it.
    OutboxChanged(Vec<OutboxItem>),
    /// The exact prefix committed for this merge attempt, in request order.
    /// Published once for a valid receipt, including an empty prefix when
    /// preflight fails. Only rows after this prefix are safe to submit again.
    /// Queued messages may already have left the outbox.
    MergeQueued {
        #[debug(skip)]
        receipt: Bytes,
        account: AccountId,
        identity: Option<IdentityId>,
        first: crate::ComposeId,
        rows: u32,
        queued: Vec<OutboxId>,
    },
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
        #[debug(skip)]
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
        #[debug(skip)]
        user_code: String,
        #[debug(skip)]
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
    /// The account's server keeps failing to provide some messages, so the
    /// sync went on without them: they may be missing or out of date here
    /// until a later attempt gets them. Sent once for each such message in
    /// a session, together for those of one round.
    MailIncomplete {
        account: AccountId,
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
    /// What an import of contacts did: published exactly once by each
    /// [`Command::ImportVcard`] or [`Command::ImportVcardChecked`] that is
    /// answered `Ok`, before the answer.
    ContactsImported(crate::ContactImport),
    /// A reviewed local roster finished. Only counts are broadcast.
    ContactRosterImported(crate::ContactImport),
    /// The account's CardDAV server after a change made here.
    CardDavChanged {
        account: AccountId,
        settings: Option<CardDavSettings>,
    },
    /// The calendars after a change made here: ask again with
    /// [`Query::Calendars`].
    CalendarsChanged,
    /// Events of the calendars changed: ask again with
    /// [`Query::CalendarEvents`].
    CalendarEventsChanged,
    /// An event's reminder came due while the engine runs.
    CalendarReminder {
        /// Identifies this delivery without exposing an organizer's UID.
        /// Earlier versions only supplied the event's reusable row id.
        #[serde(default)]
        #[debug(skip)]
        token: Option<String>,
        event: CalendarEventId,
        calendar: CalendarId,
        /// The start of the occurrence the reminder is for, seconds since the
        /// Unix epoch.
        occurrence: i64,
        /// The instant the occurrence starts where the person is; for a
        /// whole day, the start of that day there. It may have passed.
        #[serde(default)]
        start: i64,
        /// The instant after which this reminder can no longer be deferred.
        #[serde(default)]
        end: i64,
        #[serde(default)]
        all_day: bool,
        minutes_before: u32,
        summary: String,
        location: Option<String>,
    },
    /// The remote content rules after a change made here, replacing what
    /// was known.
    RemoteContentRulesChanged(Vec<RemoteContentRule>),
    /// The saved searches after a change made here, by name, replacing what
    /// was known.
    SavedSearchesChanged(Vec<SavedSearch>),
    MessageRecordChanged {
        message: MessageId,
    },
    MessageRecordsImported {
        account: AccountId,
    },
    /// A one-click request was accepted and its local timestamp saved.
    UnsubscribeRequested {
        message: MessageId,
        at: i64,
    },
    /// The local follow-up's one-shot reminder was consumed.
    TaskReminder {
        message: MessageId,
        subject: String,
        at: i64,
    },
    AttachmentCacheCleared {
        bytes: u64,
    },
    /// The tags after a change made here, by name, replacing what was known.
    TagsChanged(Vec<Tag>),
    /// The keyserver list after a change made here, replacing what was
    /// known.
    KeyserversChanged(Vec<Keyserver>),
    /// Every publication of a key after one started or moved on, replacing
    /// what was known.
    KeyPublicationsChanged(Vec<KeyPublication>),
    /// The message templates after a change made here, by name, replacing
    /// what was known.
    TemplatesChanged(Vec<Template>),
    MergeHistoryChanged {
        account: AccountId,
    },
    /// The reply reminders after a change made here, replacing what was
    /// known.
    ReplyRemindersChanged(Vec<ReplyReminder>),
    /// The reminders of these sent messages came due without an answer: the
    /// messages are flagged for follow-up (see [`ReplyReminder`]).
    FollowUpNeeded {
        messages: Vec<MessageId>,
    },
    /// The retention policies after a change made here, replacing what was
    /// known.
    RetentionChanged(Vec<RetentionPolicy>),
    /// What an import did, after the events of its messages: published
    /// exactly once by each [`Command::ImportMessages`],
    /// [`Command::ImportMaildir`], [`Command::ImportMaildirTree`],
    /// [`Command::RetryMailImport`] and [`Command::ImportMailTracked`] that
    /// is answered `Ok`, before the answer. An import that fails after it
    /// stored or skipped a message is answered `Ok` too, with
    /// [`ImportReport::failure`](crate::ImportReport) set, because its
    /// messages stay. One that is refused or fails before that changed no
    /// folder's mail: it is answered with the failure and publishes none.
    MailImported(crate::ImportReport),
    /// Progress of an export that can be stopped by [`Command::StopExport`].
    /// Sent once its messages are counted, about every second from then on,
    /// and at its last message.
    ExportProgress(crate::ExportProgress),
    /// What a restored backup did, after the events of its changes.
    BackupRestored(crate::RestoreReport),
    /// [`Command::ApplySettings`] ended.
    SettingsApplied(crate::SettingsApplied),
    /// The new mail settings after a change made here, replacing what was
    /// known.
    NewMailSettingsChanged(crate::NewMailSettings),
    /// The screening switch and the decisions about senders after a change,
    /// replacing what was known.
    SenderPoliciesChanged(crate::SenderPolicies),
    /// The answer to [`Query::ScreenedSenders`] changed: ask again.
    ScreenedSendersChanged,
    /// What the sender domain shows as its brand logo now (see
    /// [`Query::SenderLogos`]); `None`: none any more.
    SenderLogoChanged {
        domain: String,
        logo: Option<SenderLogo>,
    },
    /// The sender domain's website icon now (see [`Query::SiteIcons`]);
    /// `None`: none any more.
    SiteIconChanged {
        domain: String,
        icon: Option<crate::SiteIcon>,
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
        AddressVerification, ArcResult, Attachment, AttachmentContent, Auth, AuthVerdict,
        ComposeId, Correspondent, CryptoScheme, DeliveryAction, DkimAlgorithm, DkimSignatureResult,
        DmarcAlignment, DmarcPolicy, DmarcPsd, DmarcResult, Endpoint, FailureKind, GmailSettings,
        GraphSettings, ImapSettings, JmapSettings, KeyAlgorithm, KeyOrigin, KeyPublicationState,
        KeyserverProtocol, MailCategory, MailView, MailboxRole, MarkCertificate, MatchKind,
        MessageFlags, MessageSecurity, NewAttachment, OperationKind, OutboxKind, OutboxState,
        Pop3Retention, Pop3Settings, ProtectedHeaders, Protection, QuotaLimit, QuotaResource,
        QuoteKind, QuoteLabels, QuoteStyle, ReceiptDisposition, ReceiptKind, RemoteSearch, Report,
        ReportKind, ReportRecipient, ReportedAuthentication, ReportedDkim, RuleAction,
        RuleCondition, RuleHost, SearchCriteria, SearchCursor, SearchScope, SearchSnippet,
        SecretKeyFormat, Security, Signature, SignatureStatus, SpfCheck, SpfIdentity, SpfReport,
        SpfVerdict, TextMatch, Unsubscribe, VerificationStatus,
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
            client_auth: crate::OAuthClientAuth::PrivateKeyJwt,
            registration_endpoint: Some("https://id.example.org/register".to_owned()),
            auth_methods_supported: vec!["none".to_owned()],
            initial_access_token: Some("token".to_owned()),
            private_key: Some("key".to_owned()),
            private_key_id: Some("kid".to_owned()),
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

    /// A client that does not say what a sign-in is for gets the engine's
    /// choice.
    #[test]
    fn older_json_of_a_sign_in_without_settings_still_reads() {
        let account = AccountId::new(4);
        let provider = OAuthProvider::Microsoft;
        for (json, expected) in [
            (
                r#"{"type":"authorize","data":{"account":4,"provider":"microsoft"}}"#,
                Command::Authorize {
                    account,
                    provider: provider.clone(),
                    settings: None,
                },
            ),
            (
                r#"{"type":"authorize_with_device_code","data":{"account":4,"provider":"microsoft"}}"#,
                Command::AuthorizeWithDeviceCode {
                    account,
                    provider,
                    settings: None,
                },
            ),
        ] {
            assert_eq!(serde_json::from_str::<Command>(json).unwrap(), expected);
        }
    }

    #[test]
    fn summary_reads_legacy_attachment_bits_and_keeps_unknown_distinct() {
        let mut json = serde_json::to_value(summary()).unwrap();
        for has_files in [true, false] {
            json.as_object_mut().unwrap().insert(
                "has_attachments".to_owned(),
                serde_json::Value::Bool(has_files),
            );
            let read: MessageSummary = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(read.has_attachments, Some(has_files));
        }
        json.as_object_mut().unwrap().remove("has_attachments");
        let read: MessageSummary = serde_json::from_value(json).unwrap();
        assert_eq!(read.has_attachments, None);
        let json = serde_json::to_value(read).unwrap();
        assert_eq!(json.get("has_attachments"), Some(&serde_json::Value::Null));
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
                    RuleAction::ForwardAsAttachment(address()),
                    RuleAction::Redirect(address()),
                    RuleAction::Discard,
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
            seconds: Some(90),
            fcc: Some(MailboxId::new(5)),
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
            sync_interval_secs: Some(30),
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
            has_older: true,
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
            has_attachments: Some(true),
            preview: Some("Hello".to_owned()),
            snoozed_until: Some(1_764_633_600),
            returned_at: None,
            focused: Some(true),
            priority: Some(crate::Priority::High),
            sensitivity: Some(crate::Sensitivity::Private),
            list_id: Some("dev.lists.example.org".to_owned()),
            unsubscribe_hint: Some(crate::UnsubscribeHint::OneClick),
            follow_up: Some(crate::FollowUp {
                due: Some(1_764_600_000),
                completed: None,
            }),
            tags: vec![TagId::new(4)],
            pinned: true,
            set_aside: true,
            muted: true,
            screening: crate::Screening::Held,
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
            signature_position: crate::SignaturePosition::Above,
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
            signature_position: crate::SignaturePosition::Below,
        }
    }

    fn draft() -> Draft {
        Draft {
            compose: ComposeId(11),
            account: AccountId::new(7),
            identity: None,
            expected_sender: None,
            expected_mailbox: None,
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
            deliver_by: Some(crate::DeliverBy {
                seconds: 3600,
                mode: crate::DeliverByMode::Notify,
                trace: true,
            }),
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

    #[test]
    fn only_formal_meeting_changes_add_a_notice_to_the_outbox() {
        let mut item = outbox_item();
        let legacy = serde_json::to_value(&item).unwrap();
        assert!(legacy.get("meeting_notice").is_none());
        assert_eq!(serde_json::from_value::<OutboxItem>(legacy).unwrap(), item);
        for notice in [crate::MeetingNotice::Update, crate::MeetingNotice::Cancel] {
            item.meeting_notice = Some(notice);
            let json = serde_json::to_value(&item).unwrap();
            assert_eq!(serde_json::from_value::<OutboxItem>(json).unwrap(), item);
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
            state: OutboxState::Failed(
                Failure::new(FailureKind::Unavailable, "offline").with_status("4.4.1"),
            ),
            undo: Some(crate::SendUndo {
                until: 1_764_547_320,
                on_server: true,
                cancellation_requested: true,
            }),
            scheduled: Some(crate::Scheduled {
                at: 1_764_547_400,
                on_server: true,
                cancelable: false,
                cancellation_requested: false,
            }),
            accepted: true,
            partial: true,
            meeting_notice: None,
            invitation_reply: None,
            undelivered: vec![
                crate::BlindCopy {
                    address: "carol@example.org".to_owned(),
                    state: crate::BlindCopyState::Waiting,
                },
                crate::BlindCopy {
                    address: "dave@example.org".to_owned(),
                    state: crate::BlindCopyState::Refused(
                        Failure::new(FailureKind::Unavailable, "no such user").with_status("5.1.1"),
                    ),
                },
                crate::BlindCopy {
                    address: "erin@example.org".to_owned(),
                    state: crate::BlindCopyState::Unconfirmed,
                },
            ],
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
            revoked: true,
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
                body_length_limited: true,
                unsigned_tail: true,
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
                dmarc_domain: Some("example.org".to_owned()),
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
                unsigned_tail: true,
                several_from: true,
            },
            spf: Some(SpfCheck {
                result: SpfVerdict::Pass,
                identity: SpfIdentity::MailFrom,
                domain: "example.org".to_owned(),
                client_ip: "2001:db8::1".parse().unwrap(),
                helo: Some("mail.example.org".to_owned()),
                explanation: None,
            }),
            arrived: false,
        }
    }

    #[test]
    fn gmail_message_scope_uses_snake_case_view_names() {
        use crate::GmailView;

        let all = MailboxId::new(3);
        for (view, name) in [
            (GmailView::Archive, "archive"),
            (GmailView::Important, "important"),
            (GmailView::Starred, "starred"),
            (GmailView::Personal, "personal"),
            (GmailView::Social, "social"),
            (GmailView::Promotions, "promotions"),
            (GmailView::Updates, "updates"),
            (GmailView::Forums, "forums"),
        ] {
            let scope = MessageScope::Gmail { all, view };
            let json = serde_json::json!({ "type": "gmail", "data": { "all": 3, "view": name } });
            assert_eq!(serde_json::to_value(scope).unwrap(), json);
            assert_eq!(serde_json::from_value::<MessageScope>(json).unwrap(), scope);
        }
        let scope = MessageScope::Gmail {
            all,
            view: GmailView::Archive,
        };
        round_trip(&Query::Messages {
            scope,
            before: Some(MessageId::new(9)),
            limit: 20,
        });
        round_trip(&Query::Threads {
            scope,
            before: Some(ThreadId::new(4)),
            limit: 20,
        });
    }

    #[test]
    fn changing_servers_with_queued_mail_survives_json() {
        let account = AccountId::new(8);
        let expected = vec![OutboxId::new(3), OutboxId::new(7)];
        round_trip(&Query::OutgoingServerChange {
            account,
            settings: Box::new(settings()),
        });
        round_trip(&Response::OutgoingServerChange(expected.clone()));
        round_trip(&Command::ConfigureAccountChecked {
            id: account,
            previous: Box::new(settings()),
            settings: settings(),
            secret: Some("password".into()),
            expected,
        });
    }

    #[test]
    fn checked_search_and_its_local_fallback_survive_json() {
        round_trip(&Query::SearchChecked {
            search: Search {
                scope: SearchScope::Account(AccountId::new(3)),
                criteria: SearchCriteria {
                    text: Some("invoice".to_owned()),
                    ..SearchCriteria::default()
                },
                remote: true,
                limit: 30,
                cursor: Some(SearchCursor::after(&summary())),
            },
            address: address(),
            settings: settings(),
        });
        round_trip(&Response::SearchChecked(SearchResult {
            messages: vec![summary()],
            remote: RemoteSearch::NotRequested,
            next: None,
            snippets: Vec::new(),
        }));
    }

    #[test]
    fn account_removal_review_survives_json() {
        let account = AccountId::new(8);
        let expected = crate::AccountRemovalImpact {
            account,
            local: crate::AccountRemovalData {
                pop3_originals: 29,
                contact_changes: 2,
                invitations: 1,
                ..Default::default()
            },
            unsent: 1,
            server_held: 2,
            returned: 8,
            unconfirmed: 3,
            unfinished: 4,
            operations: 5,
            private_keys: 6,
            signing_keys: 7,
            local_rules: true,
            version: crate::Bytes(vec![1, 2]),
        };
        round_trip(&Query::AccountRemovalImpact(account));
        round_trip(&Response::AccountRemovalImpact(expected.clone()));
        round_trip(&Command::RemoveAccountChecked {
            id: account,
            expected,
        });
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
        round_trip(&Query::ThreadPage {
            id: ThreadId::new(4),
            exclude: id,
            after: Some(crate::CorrespondenceCursor {
                date: 123,
                id: MessageId::new(8),
            }),
            limit: 20,
        });
        round_trip(&Query::UnsubscribeMethod { message: id });
        round_trip(&Query::UnsubscribeMail { message: id });
        round_trip(&Response::UnsubscribeMail(UnsubscribeMethod::None));
        round_trip(&crate::Failure::new(
            crate::FailureKind::Unsubscribe(crate::UnsubscribeError::Blocked),
            "blocked",
        ));
        round_trip(&Query::ExportMessages {
            messages: vec![id],
            format: MessageFormat::Mbox,
        });
        round_trip(&Query::MessageBody { id });
        round_trip(&Query::ReaderBody {
            id,
            local_only: true,
        });
        round_trip(&Response::ReaderBody(None));
        round_trip(&Query::RemoteHtml { id });
        round_trip(&Query::Translate(TranslationRequest {
            provider: crate::TranslationProvider::GoogleFree,
            source: None,
            target: "zh-CN".to_owned(),
            texts: vec!["Hello".to_owned(), "World".to_owned()],
        }));
        round_trip(&Response::Translate(TranslationResult {
            provider: crate::TranslationProvider::GoogleFree,
            detected_source: Some("en".to_owned()),
            translations: vec!["你好".to_owned(), "世界".to_owned()],
        }));
        round_trip(&Query::MessageSource { id });
        let folder = MailboxId::new(11);
        round_trip(&Query::MailOriginals(crate::OriginalScope::Selection(
            vec![id],
        )));
        round_trip(&Query::MailOriginals(crate::OriginalScope::Folder(folder)));
        round_trip(&Query::MailOriginals(crate::OriginalScope::FolderUpTo {
            mailbox: folder,
            max_bytes: 10 * 1024 * 1024,
        }));
        round_trip(&Response::MailOriginals(vec![crate::MailOriginal {
            message: id,
            account: AccountId::new(3),
            mailbox: folder,
            generation: 4,
            size: 85,
            local: false,
        }]));
        round_trip(&Query::DownloadOriginal {
            message: id,
            mailbox: folder,
            generation: 4,
        });
        round_trip(&Response::DownloadOriginal(85));
        round_trip(&Query::ForwardedMessage { id });
        round_trip(&Query::MessageAuthentication { id });
        round_trip(&Query::SenderLogo { message: id });
        round_trip(&Query::SenderLogos);
        round_trip(&Query::SiteIcons);
        round_trip(&Query::DkimKey {
            identity: IdentityId::new(2),
        });
        round_trip(&Query::DkimPublication {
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
                saved_since: Some(1_700_100_000),
                saved_before: Some(1_700_200_000),
                older_than: Some(86_400),
                younger_than: Some(604_800),
                fuzzy: true,
                ..SearchCriteria::default()
            },
            remote: true,
            limit: 100,
            cursor: Some(SearchCursor::after(&summary())),
        }));
        assert_eq!(
            SearchCursor::after(&summary()).position(),
            Some((1_764_547_200, MessageId::new(9)))
        );
        round_trip(&Query::Search(Search {
            scope: SearchScope::Role(MailboxRole::Inbox),
            criteria: SearchCriteria {
                attachment_name: Some("report".to_owned()),
                attachment_type: Some("application/pdf".to_owned()),
                ..SearchCriteria::default()
            },
            remote: false,
            limit: 20,
            cursor: None,
        }));
        round_trip(&Query::JunkFilter { account });
        round_trip(&Query::SyncStates);
        round_trip(&Query::PendingOperations);
        round_trip(&Query::Identities);
        round_trip(&Query::Outbox);
        round_trip(&Query::Keys);
        round_trip(&Query::ExportKey { id: KeyId::new(1) });
        round_trip(&Query::RevocationCertificate { id: KeyId::new(1) });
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
        round_trip(&Query::QuotaRoots { account });
        round_trip(&Response::QuotaRoots(vec![crate::QuotaRoot {
            root: "user".to_owned(),
            quotas: Vec::new(),
            others: vec![crate::OtherQuota {
                resource: "X-FILES".to_owned(),
                used: 1,
                limit: 2,
            }],
        }]));
        round_trip(&Query::JmapAccounts { account });
        round_trip(&Query::JmapOpenedAccount { account });
        round_trip(&Response::JmapOpenedAccount(None));
        round_trip(&Response::JmapOpenedAccount(Some("A2".to_owned())));
        round_trip(&Query::StrandedOutgoing { account });
        round_trip(&Query::SharingPrincipals { account });
        round_trip(&Response::JmapAccounts(vec![crate::JmapAccount {
            id: "A2".to_owned(),
            name: "Team".to_owned(),
            is_personal: false,
            is_read_only: true,
        }]));
        round_trip(&Response::SharingPrincipals(vec![
            crate::SharingPrincipal {
                id: "p1".to_owned(),
                kind: crate::PrincipalKind::Group,
                name: "Staff".to_owned(),
                email: Some("staff@example.com".to_owned()),
            },
        ]));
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
            others: vec!["mayRename".to_owned()],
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
        round_trip(&Command::SetQuota {
            account,
            root: "user".to_owned(),
            limits: vec![
                QuotaLimit {
                    resource: QuotaResource::Storage,
                    limit: 10 * 1024 * 1024,
                },
                QuotaLimit {
                    resource: QuotaResource::Messages,
                    limit: 5000,
                },
            ],
        });
        round_trip(&Command::ReportPhishing { messages: vec![id] });
        round_trip(&Query::ReceiptReport { message: id });
        round_trip(&Query::ReceiptPending { message: id });
        round_trip(&Query::AbuseContact { message: id });
        round_trip(&Query::CodeExposure { id });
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
        round_trip(&Response::Thread(vec![crate::ThreadNode {
            message: summary(),
            parent: Some(MessageId::new(8)),
            depth: 1,
        }]));
        round_trip(&Response::ThreadPage(crate::CorrespondencePage {
            messages: vec![summary()],
            next: None,
        }));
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
            verification_code: Some(Box::new(crate::VerificationCode {
                code: "012345".into(),
                expires_at: Some(1_800_000_000),
            })),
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
                location: crate::AttachmentLocation::Remote,
            }],
            calendars: vec![Attachment {
                part: PartId("1.3".to_owned()),
                name: Some("invite.ics".to_owned()),
                mime_type: "text/calendar".to_owned(),
                size: 10,
                content_id: None,
                inline: false,
                location: crate::AttachmentLocation::Remote,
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
                advertised_one_click: true,
                blocked: false,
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
                transparent: None,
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
                exdates: Vec::new(),
                status: Some(crate::EventStatus::Confirmed),
                comment: None,
                organizer: Some(crate::Participant {
                    address: "ada@example.org".to_owned(),
                    name: None,
                    role: crate::ParticipantRole::Chair,
                    status: crate::ParticipationStatus::Accepted,
                    rsvp: false,
                }),
                sent_by: Some("grace@example.org".to_owned()),
                attendees: Vec::new(),
                exceptions: Vec::new(),
                state: crate::InvitationState {
                    cancelled: false,
                    superseded: true,
                    response: Some(InvitationResponse::Tentative),
                    refused: true,
                    unexpanded_recurrence: true,
                },
            })),
            safe_html: Some("<p>Hello</p>".to_owned()),
            blocked_remote: 2,
            loadable_remote: 1,
            unloadable_remote: 1,
            remote_allowed: false,
            priority: Some(crate::Priority::Low),
            sensitivity: Some(crate::Sensitivity::Personal),
            list: Some(Box::new(crate::ListInfo {
                id: "dev.lists.example.org".to_owned(),
                post: Some("mailto:dev@example.org".to_owned()),
                archive: None,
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
        assert!(body.calendars.is_empty());
        assert_eq!((body.loadable_remote, body.unloadable_remote), (0, 0));
        assert!(
            !serde_json::to_string(&body).unwrap().contains("report"),
            "an absent report is not written"
        );
        round_trip(&Response::MessageSource(MessageSource {
            id,
            raw: Bytes(b"Subject: x\r\n\r\nbody".to_vec()),
        }));
        round_trip(&Response::ForwardedMessage(Bytes(
            b"Subject: x\r\n\r\nbody".to_vec(),
        )));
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
        round_trip(&Response::SenderLogos(vec![DomainLogo {
            domain: "mail.example.org".to_owned(),
            logo: crate::SenderLogo {
                domain: "example.org".to_owned(),
                selector: "default".to_owned(),
                svg: Bytes(b"<svg/>".to_vec()),
                verified: false,
                certificate: None,
            },
        }]));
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
            next: Some(SearchCursor::after(&summary())),
            snippets: vec![SearchSnippet {
                message: id,
                text: "the <mark>invoice</mark> is due".to_owned(),
            }],
        }));
        round_trip(&Response::Search(SearchResult {
            messages: Vec::new(),
            remote: RemoteSearch::NotRequested,
            next: None,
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
        round_trip(&Response::Thread(vec![crate::ThreadNode {
            message: unsnoozed.clone(),
            parent: None,
            depth: 0,
        }]));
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
        let mut answer = outbox_item();
        answer.invitation_reply = Some(crate::InvitationReply {
            message: MessageId::new(6),
            uid: "weekly@example.org".to_owned(),
            sequence: 2,
            recurrence_id: None,
            response: crate::InvitationResponse::Accepted,
        });
        round_trip(&Response::Outbox(vec![outbox_item(), answer]));
        round_trip(&Response::Keys(vec![key()]));
        round_trip(&Response::ExportKey("-----BEGIN PGP".to_owned()));
        round_trip(&Response::RevocationCertificate(
            "-----BEGIN PGP".to_owned(),
        ));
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
        round_trip(&Response::ReceiptPending(true));
        round_trip(&Response::AbuseContact(Some(
            "abuse@example.net".to_owned(),
        )));
        round_trip(&Response::CodeExposure(CodeExposure::Possible));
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
            deliver_by: Some(0),
            enhanced_status_codes: true,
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
            Command::OpenMailbox {
                id: account,
                settings: settings(),
                secret: None,
                abandon: vec![OutboxId::new(5)],
            },
            Command::RemoveAccount { id: account },
            Command::UpdateAccount {
                id: account,
                display_name: "Ada L.".to_owned(),
            },
            Command::SetAccountSyncInterval {
                id: account,
                interval_secs: Some(30),
            },
            Command::SetAccountSyncInterval {
                id: account,
                interval_secs: None,
            },
            Command::DiscardOperation {
                id: OperationId::new(12),
            },
            Command::Authorize {
                account,
                provider: OAuthProvider::Microsoft,
                settings: Some(ServerSettings::Graph(GraphSettings::default())),
            },
            Command::Authorize {
                account,
                provider: OAuthProvider::Custom(Box::new(custom_oauth())),
                settings: None,
            },
            Command::AuthorizeWithDeviceCode {
                account,
                provider: OAuthProvider::Microsoft,
                settings: Some(ServerSettings::Graph(GraphSettings::default())),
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
            Command::UndoMessageMoves {
                moves: vec![crate::MessageMove {
                    message: id,
                    from: mailbox_id,
                    to: MailboxId::new(2),
                    junk_keywords: Some(vec![crate::KEYWORD_NOT_JUNK.to_owned()]),
                }],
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
                role: Some(MailboxRole::Archive),
            },
            Command::RenameMailbox {
                id: mailbox_id,
                parent: None,
                name: "Old".to_owned(),
            },
            Command::DeleteMailbox { id: mailbox_id },
            Command::EmptyMailbox { id: mailbox_id },
            Command::MarkAllRead {
                scope: MessageScope::Mailbox(mailbox_id),
            },
            Command::MarkAllRead {
                scope: MessageScope::View(MailView::Category(MailCategory::Promotions)),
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
            Command::TakeBackOutgoing {
                id: OutboxId::new(5),
            },
            Command::ReturnHeldOutgoing {
                id: OutboxId::new(5),
                account: AccountId::new(7),
                compose: crate::ComposeId(8),
            },
            Command::EndUndoWindows,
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
            Command::UnsubscribeConfirmed {
                id,
                method: UnsubscribeMethod::OneClick,
            },
            Command::UnsubscribeListOnce {
                message: id,
                expected: crate::SubscriptionKey {
                    account: AccountId::new(7),
                    sender: "news@example.org".into(),
                    list: "weekly.example.org".into(),
                },
            },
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
                    version: crate::OpenPgpVersion::V6,
                },
            },
            Command::RevokeKey {
                id: KeyId::new(1),
                reason: crate::KeyRevocationReason::Compromised,
                description: "laptop lost".to_owned(),
            },
            Command::SetKeyExpiry {
                id: KeyId::new(1),
                expires_in_days: Some(90),
            },
            Command::SetKeyExpiry {
                id: KeyId::new(1),
                expires_in_days: None,
            },
            Command::ChangeKeyPassphrase {
                id: KeyId::new(1),
                current: Some("old".to_owned()),
                new: None,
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
            Event::TransferOriginalsKept { ids: vec![id] },
            Event::sync_state(account, SyncState::Syncing),
            Event::NewMail {
                account,
                messages: vec![id],
                vip: vec![id],
                personal: vec![id],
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
            Event::MailIncomplete { account },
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
                client_certificate: None,
                search: crate::DirectorySearch {
                    result_limit: Some(100),
                    filter: Some("(|(cn=*%s*)(uid=%s))".to_owned()),
                    attributes: vec!["proxyAddresses".to_owned()],
                },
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
            public_key_sha256: Some("CD".repeat(32)),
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
        let lookup = |account| Query::ServerCertificate {
            protocol: ServerProtocol::ManageSieve,
            endpoint: endpoint("imap.example.com", 4190, Security::StartTls),
            account,
        };
        round_trip(&lookup(None));
        round_trip(&lookup(Some(crate::AccountId::new(2))));
        let mut unnamed = serde_json::to_value(lookup(None)).unwrap();
        unnamed["data"].as_object_mut().unwrap().remove("account");
        assert_eq!(
            serde_json::from_value::<Query>(unnamed).unwrap(),
            lookup(None)
        );
        round_trip(&Response::NetworkSettings(network_settings()));
        round_trip(&Response::NetworkSettings(NetworkSettings::default()));
        round_trip(&Response::ServerCertificate(vec![certificate()]));
        round_trip(&Query::SystemProxy);
        round_trip(&Response::SystemProxy(crate::SystemProxy {
            source: crate::SystemProxySource::Environment,
            proxies: vec![crate::SystemProxyEntry {
                traffic: crate::ProxyTraffic::All,
                kind: crate::ProxyKind::Socks5,
                host: "127.0.0.1".to_owned(),
                port: 7890,
            }],
            exceptions: vec!["*.local".to_owned()],
            script_ignored: true,
            detection_ignored: false,
            problem: Some(crate::SystemProxyProblem::UnusableVariable(
                "ALL_PROXY".to_owned(),
            )),
        }));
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
    fn debug_hides_credentials_without_changing_what_reaches_the_engine() {
        const PRIVATE: &str = "fixture-private-value";
        fn check<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: T) {
            assert!(serde_json::to_string(&value).unwrap().contains(PRIVATE));
            round_trip(&value);
            assert!(!format!("{value:?}").contains(PRIVATE));
            assert!(!format!("{value:#?}").contains(PRIVATE));
        }
        let id = AccountId::new(42);
        let key = KeyId::new(6);
        check(Command::ConfigureAccount {
            id,
            settings: settings(),
            secret: Some(PRIVATE.into()),
        });
        check(Command::ConfigureAccountChecked {
            id,
            previous: Box::new(settings()),
            settings: settings(),
            expected: vec![OutboxId::new(8)],
            secret: Some(PRIVATE.into()),
        });
        check(Command::OpenMailbox {
            id,
            settings: settings(),
            secret: Some(PRIVATE.into()),
            abandon: vec![],
        });
        check(Query::DiscoverCardDav {
            account: id,
            username: None,
            password: Some(PRIVATE.into()),
        });
        check(Command::SetCardDav {
            account: id,
            settings: None,
            password: Some(PRIVATE.into()),
        });
        check(Event::AuthorizationRequested {
            account: id,
            provider: OAuthProvider::Google,
            url: format!("https://example.org/auth?state={PRIVATE}"),
        });
        check(Command::CompleteAuthorization {
            account: id,
            redirect_url: format!("https://example.org/redirect?code={PRIVATE}"),
        });
        check(Event::DeviceCodeIssued {
            account: id,
            provider: OAuthProvider::Microsoft,
            user_code: PRIVATE.into(),
            verification_uri: format!("https://example.org/verify?code={PRIVATE}"),
            expires_at: 999,
        });
        check(Query::ExportBackup {
            secret_key_passphrase: Some(PRIVATE.into()),
        });
        check(Query::ExportSecretKey {
            id: key,
            passphrase: PRIVATE.into(),
        });
        check(Command::UnlockKey {
            id: key,
            passphrase: PRIVATE.into(),
        });
        check(Command::ChangeKeyPassphrase {
            id: key,
            current: Some(format!("old-{PRIVATE}")),
            new: Some(format!("new-{PRIVATE}")),
        });
        check(Command::ImportKey(KeyImport {
            account: Some(id),
            data: Bytes::default(),
            passphrase: Some(PRIVATE.into()),
        }));
        check(Command::GenerateKey {
            account: id,
            options: KeyGeneration {
                passphrase: Some(PRIVATE.into()),
                ..Default::default()
            },
        });
        check(DkimKeySource::Import {
            private_key: PRIVATE.into(),
        });
        check(Response::AutocryptSetupCode(PRIVATE.into()));
        check(Command::SendAutocryptSetupMessage {
            account: id,
            setup_code: PRIVATE.into(),
        });
        check(Query::AppendAttachmentStage {
            token: PRIVATE.into(),
            offset: 0,
            bytes: Bytes::default(),
        });
        check(Response::StageAttachment(PRIVATE.into()));
    }

    #[test]
    fn diagnostic_search_requests_keep_scope_without_terms_or_server_logins() {
        let terms = Some("private-invoice".to_owned());
        let search = Search {
            scope: SearchScope::Account(AccountId::new(7)),
            criteria: SearchCriteria {
                text: terms.clone(),
                from: terms.clone(),
                to: terms.clone(),
                subject: terms.clone(),
                body: terms.clone(),
                attachment_name: terms.clone(),
                ..Default::default()
            },
            remote: true,
            cursor: None,
            limit: 8,
        };
        for request in [
            Query::Search(search.clone()),
            Query::SearchChecked {
                search,
                address: address(),
                settings: settings(),
            },
            Query::AttachmentResults {
                filter: crate::AttachmentFilter {
                    query: "private-invoice".into(),
                    from: terms.clone(),
                    to: terms,
                    ..Default::default()
                },
                offset: 0,
                limit: 8,
            },
        ] {
            round_trip(&request);
            let diagnostic = format!("{request:?}");
            assert!(diagnostic.contains("limit: 8"));
            assert!(!diagnostic.contains("private-invoice"));
            assert!(!diagnostic.contains("example.com"));
        }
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
            client_certificate: Some(crate::KeyId::new(4)),
            search: crate::DirectorySearch::default(),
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
        round_trip(&Query::DiscoverCertificates {
            address: "ada@example.com".to_owned(),
        });
        round_trip(&Response::DiscoveredCertificates(vec![
            DiscoveredCertificate {
                fingerprint: "AB".repeat(32),
                subject: "Ada Lovelace".to_owned(),
                addresses: vec!["ada@example.com".to_owned()],
                not_before: 1,
                not_after: Some(2),
                encrypted: true,
            },
        ]));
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
                client_certificate: None,
                search: crate::DirectorySearch::default(),
            }),
            Command::RemoveDirectory {
                id: DirectoryId::new(3),
            },
            Command::ImportDiscoveredCertificate {
                address: "ada@example.com".to_owned(),
                fingerprint: "AB".repeat(32),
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
    fn a_directory_kept_before_search_settings_reads_with_the_defaults() {
        let old = serde_json::json!({
            "id": 1,
            "name": "Corp",
            "host": "ldap.example.com",
            "port": 636,
            "security": "tls",
            "base_dn": "dc=example,dc=com",
            "bind_dn": null,
        });
        let directory: Directory = serde_json::from_value(old).unwrap();
        assert_eq!(directory.client_certificate, None);
        assert_eq!(directory.search, crate::DirectorySearch::default());
    }

    #[test]
    fn the_revoked_status_and_directory_origin_round_trip() {
        round_trip(&SignatureStatus::Revoked);
        round_trip(&KeyOrigin::Directory);
    }

    #[test]
    fn attachment_change_classifies_old_and_new_wire_events() {
        use crate::AttachmentChange;
        for (wire, expected) in [
            ("attachment_index_changed", AttachmentChange::Catalog),
            ("attachment_usage_changed", AttachmentChange::Results),
        ] {
            let event: Event = serde_json::from_value(serde_json::json!({"type": wire})).unwrap();
            assert_eq!(event.attachment_change(), Some(expected));
        }
        for change in [
            AttachmentChange::Availability,
            AttachmentChange::Retention,
            AttachmentChange::RecentUsage,
        ] {
            let event = Event::AttachmentChanged { change };
            assert_eq!(event.attachment_change(), Some(change));
            round_trip(&event);
        }
    }

    #[test]
    fn attachment_stage_preserves_binary_prefix_and_large_offset() {
        let token = "test-stage".to_owned();
        let probe = crate::StagedProbe {
            size: 1 << 34,
            prefix: Bytes(vec![0, 128, 255]),
            sha256: "a".repeat(64),
        };
        round_trip(&Query::BeginAttachmentStage { size: probe.size });
        round_trip(&Query::AppendAttachmentStage {
            token: token.clone(),
            offset: probe.size - 3,
            bytes: probe.prefix.clone(),
        });
        round_trip(&Query::FinishAttachmentStage {
            token: token.clone(),
        });
        round_trip(&Query::StagedAttachmentProbe { token });
        round_trip(&Response::FinishAttachmentStage(probe.clone()));
        round_trip(&Response::StagedAttachmentProbe(Some(probe)));
    }

    #[test]
    fn attachment_catalog_round_trips() {
        let account = AccountId::new(2);
        let expected = crate::AttachmentCache {
            evictable: 50,
            pinned: 90,
        };
        round_trip(&Query::AccountAttachmentCache(account));
        round_trip(&Response::AccountAttachmentCache(expected));
        for account in [None, Some(account)] {
            round_trip(&Command::ClearAttachmentCacheChecked { account, expected });
        }
        let source = crate::AttachmentRef {
            message: MessageId::new(8),
            generation: 23,
            part: crate::PartId("2.1".into()),
        };
        round_trip(&Query::ValidateAttachments {
            files: vec![source.clone()],
        });
        round_trip(&Query::LocalAttachmentPreview {
            source: source.clone(),
            remaining: crate::LocalAttachmentPreview::BATCH_BYTES,
        });
        for data in [None, Some(Bytes(vec![0, 128, 255]))] {
            round_trip(&Response::LocalAttachmentPreview(
                crate::LocalAttachmentPreview {
                    data,
                    inspected: 512,
                },
            ));
        }
        round_trip(&Query::SetAttachmentRetained {
            source: source.clone(),
            retained: true,
            operation: 17,
        });
        round_trip(&Command::RecordAttachmentUse {
            source: source.clone(),
        });
        round_trip(&AttachmentContent::Staged {
            token: "session-copy".into(),
            size: 37,
            source: Some(source),
            expected_sender: Some("ada@example.com".into()),
            copied_from: Some((MessageId::new(7), Some(PartId("2".into())))),
        });
        round_trip(&Event::AttachmentUsageChanged);
        round_trip(&Query::AttachmentResults {
            filter: crate::AttachmentFilter {
                query: "成本 budget".into(),
                dates: Some((-1, 1)),
                sent: Some(false),
                sort: crate::AttachmentOrder::Smallest,
                kind: crate::AttachmentCategory::Document,
                ..Default::default()
            },
            offset: 100,
            limit: 10,
        });
        round_trip(&Query::RefreshAttachmentIndex {
            account: None,
            before: None,
            limit: 50,
            cached_only: vec![AccountId::new(1)],
            download: true,
        });
        round_trip(&Response::AttachmentResults(crate::AttachmentResults {
            revision: 42,
            next: Some(50),
            total: 77,
            incomplete: 2,
            groups: Vec::new(),
        }));
        round_trip(&Command::RetryAttachments {
            account: Some(AccountId::new(1)),
        });
        round_trip(&Event::AttachmentIndexChanged);
    }

    #[test]
    fn contact_page_and_exact_lookup_round_trip() {
        use crate::{ContactScope, ContactSort, ContactSummary};

        let page = ContactPage {
            items: vec![ContactSummary {
                id: ContactId::new(8),
                uid: "uid-8".to_owned(),
                name: "张小明".to_owned(),
                organization: "Example".to_owned(),
                department: "Engineering".to_owned(),
                title: "Designer".to_owned(),
                book: Some("local".to_owned()),
                emails: Vec::new(),
                collected: false,
                uses: 3,
                last_used: Some(123),
                source: None,
            }],
            total: 4,
            initials: vec!['Z'],
            duplicate_addresses: vec![vec!["ada@example.org".to_owned()]],
        };
        round_trip(&Query::ContactTeams);
        round_trip(&Response::ContactTeams(vec![crate::ContactTeam {
            book: "local".to_owned(),
            source: None,
            organization: "Example".to_owned(),
            department: "Engineering".to_owned(),
            count: 1,
            example: "张小明".to_owned(),
        }]));
        for scope in [
            ContactScope::Team {
                book: "local".to_owned(),
                organization: Some("Example".to_owned()),
                department: None,
                title: "Designer".to_owned(),
            },
            ContactScope::Duplicates,
            ContactScope::SharedAddress {
                contact: ContactId::new(8),
                address: "ada@example.org".to_owned(),
            },
        ] {
            round_trip(&Query::ContactPage {
                request: ContactPageRequest {
                    scope,
                    ..ContactPageRequest::default()
                },
            });
        }
        round_trip(&Query::ContactPage {
            request: ContactPageRequest {
                search: "zhang".to_owned(),
                scope: ContactScope::Account(AccountId::new(2)),
                sort: ContactSort::Relevance,
                offset: 1,
                limit: 1,
            },
        });
        round_trip(&Query::ContactRemovalReview {
            people: page.items.clone(),
        });
        let expected = vec![Bytes(vec![1; 32])];
        round_trip(&Response::ContactRemovalReview(expected.clone()));
        round_trip(&Command::RemoveContactsChecked {
            people: page.items.clone(),
            expected,
        });
        round_trip(&Command::CreateContactGroupChecked {
            name: "Research".to_owned(),
            people: page.items.clone(),
        });
        let id = ContactId::new(9);
        let scope = ContactScope::Team {
            book: "local".to_owned(),
            organization: Some("Example".to_owned()),
            department: Some("Engineering".to_owned()),
            title: String::new(),
        };
        let query = Query::ContactGroupReview {
            id,
            scope: scope.clone(),
        };
        round_trip(&query);
        assert!(!format!("{query:?}").contains("Engineering"));
        let expected = Bytes(vec![7; 32]);
        let review = Response::ContactGroupReview(crate::ContactGroupReview {
            name: "Engineering".to_owned(),
            additions: page.items.clone(),
            version: expected.clone(),
            ..Default::default()
        });
        round_trip(&review);
        assert!(!format!("{review:?}").contains("Engineering"));
        round_trip(&Command::ApplyContactGroupReview {
            id,
            scope,
            expected,
            add: vec![ContactId::new(8)],
            remove: vec![ContactId::new(10)],
        });
        round_trip(&Response::ContactPage(page));
        round_trip(&Query::ContactsByEmail {
            address: "ada@example.org".to_owned(),
        });
        round_trip(&Response::ContactsByEmail(Vec::new()));
        round_trip(&Query::ContactAccounts);
        round_trip(&Response::ContactAccounts(vec![AccountId::new(2)]));
    }

    #[test]
    fn contacts_and_card_dav_round_trip() {
        use crate::{
            CardDavSettings, Contact, ContactAddress, ContactDate, ContactEmail, ContactFields,
            ContactGroup, ContactId, ContactPhone, ContactPhoto, ContactSource, ContactUrl,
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
            ..ContactFields::default()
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
        let data = Bytes(b"BEGIN:VCARD\r\nFN:Ada\r\nEND:VCARD\r\n".to_vec());
        round_trip(&Query::VcardImportReview { data: data.clone() });
        let rows = vec![crate::ContactRosterRow {
            address: "private@example.org".into(),
            department: "Operations".into(),
            ..Default::default()
        }];
        let review = Query::ContactRosterReview { rows: rows.clone() };
        round_trip(&review);
        assert!(!format!("{review:?}").contains("private@example.org"));
        round_trip(&Response::ContactRosterReview(crate::ContactRosterReview {
            outcomes: vec![crate::ContactRosterAction::Add],
            work_changes: Default::default(),
            version: Bytes(vec![1]),
        }));
        let commit = Command::ImportContactRoster {
            rows,
            expected: Bytes(vec![1]),
            fill_empty: false,
            replace_rows: vec![],
        };
        round_trip(&commit);
        assert!(!format!("{commit:?}").contains("private@example.org"));
        round_trip(&Response::VcardImportReview(crate::ContactImportReview {
            changes: crate::ContactImport {
                added: 1,
                updated: 2,
            },
            examples: vec!["Ada".to_owned()],
            version: Bytes(vec![1, 2]),
        }));
        round_trip(&Command::ImportVcardChecked {
            data,
            expected: Bytes(vec![1, 2]),
            replace_existing: false,
        });
        round_trip(&Query::CardDav {
            account: AccountId::new(2),
        });
        round_trip(&Query::DiscoverCardDav {
            account: AccountId::new(2),
            username: Some("ada".to_owned()),
            password: Some("hunter2".to_owned()),
        });
        round_trip(&Query::DiscoverCardDav {
            account: AccountId::new(2),
            username: None,
            password: None,
        });
        round_trip(&Response::Contacts(vec![contact.clone()]));
        round_trip(&Response::Contact(contact.clone()));
        round_trip(&Response::ExportVcard(Bytes(b"BEGIN:VCARD\r\n".to_vec())));
        round_trip(&Response::CardDav(Some(settings.clone())));
        round_trip(&Response::CardDav(None));
        round_trip(&Response::DiscoverCardDav(Some(settings.clone())));
        round_trip(&Response::DiscoverCardDav(None));
        for command in [
            Command::AddContact {
                fields: fields.clone(),
                account: Some(AccountId::new(2)),
                group: None,
            },
            Command::UpdateContact {
                id: ContactId::new(7),
                fields: fields.clone(),
            },
            Command::EditContactChecked {
                original: Box::new(contact.clone()),
                fields: Box::new(fields),
            },
            Command::RemoveContactChecked {
                original: Box::new(contact),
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
        round_trip(&Event::ContactsImported(crate::ContactImport {
            added: 2,
            updated: 1,
        }));
        round_trip(&Event::ContactRosterImported(crate::ContactImport {
            added: 3,
            updated: 2,
        }));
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
                group: None,
            }
        );

        // The new fields round-trip; an old payload without them reads as
        // having none, and a card without them writes no key for them.
        let full = ContactFields {
            name: "Ada Lovelace".to_owned(),
            given_name: "Ada".to_owned(),
            family_name: "Lovelace".to_owned(),
            nickname: "Countess".to_owned(),
            title: "Programmer".to_owned(),
            addresses: vec![ContactAddress {
                label: Some("home".to_owned()),
                street: "12 St James's Square".to_owned(),
                locality: "London".to_owned(),
                postal_code: "SW1Y 4JH".to_owned(),
                country: "UK".to_owned(),
                ..ContactAddress::default()
            }],
            birthday: Some(ContactDate {
                year: Some(1815),
                month: 12,
                day: 10,
            }),
            anniversary: Some(ContactDate {
                year: None,
                month: 7,
                day: 8,
            }),
            urls: vec![ContactUrl {
                url: "https://example.com/ada".to_owned(),
                label: Some("work".to_owned()),
            }],
            photo: Some(ContactPhoto {
                media_type: "image/png".to_owned(),
                data: Bytes(vec![0x89, b'P', b'N', b'G']),
            }),
            categories: vec!["friends".to_owned(), "math".to_owned()],
            ..ContactFields::default()
        };
        round_trip(&full);
        let json = serde_json::to_value(&full).unwrap();
        assert_eq!(json["photo"]["data"], "iVBORw==");
        assert_eq!(
            json["anniversary"],
            serde_json::json!({"month": 7, "day": 8})
        );
        let bare = serde_json::to_value(ContactFields::default()).unwrap();
        assert!(bare.get("photo").is_none() && bare.get("addresses").is_none());
        let old: ContactFields = serde_json::from_str(
            r#"{"name":"Ada","emails":[],"phones":[],"organization":"","notes":""}"#,
        )
        .unwrap();
        assert_eq!(
            old,
            ContactFields {
                name: "Ada".to_owned(),
                ..ContactFields::default()
            }
        );

        let group = ContactGroup {
            id: ContactId::new(11),
            uid: "urn:uuid:9f2c".to_owned(),
            name: "Friends".to_owned(),
            members: vec![ContactId::new(7), ContactId::new(9)],
            source: None,
            book: Some("local".to_owned()),
        };
        round_trip(&Query::ContactGroups);
        round_trip(&Response::ContactGroups(vec![group]));
        for command in [
            Command::AddContactGroup {
                name: "Friends".to_owned(),
                members: vec![ContactId::new(7)],
                account: Some(AccountId::new(2)),
            },
            Command::RenameContactGroup {
                id: ContactId::new(11),
                name: "Family".to_owned(),
            },
            Command::AddContactGroupMembers {
                id: ContactId::new(11),
                members: vec![ContactId::new(9)],
            },
            Command::RemoveContactGroupMembers {
                id: ContactId::new(11),
                members: vec![ContactId::new(9)],
            },
            Command::RemoveContactGroup {
                id: ContactId::new(11),
            },
        ] {
            round_trip(&command);
        }
        let command: Command =
            serde_json::from_str(r#"{"type":"add_contact_group","data":{"name":"Friends"}}"#)
                .unwrap();
        assert_eq!(
            command,
            Command::AddContactGroup {
                name: "Friends".to_owned(),
                members: Vec::new(),
                account: None,
            }
        );
    }

    #[test]
    fn local_calendar_holds_round_trip_without_logging_private_labels() {
        let hold = crate::CalendarHold {
            id: 1,
            account: AccountId::new(7),
            identity: IdentityId::new(3),
            sender: crate::EmailAddress::parse("ada@example.org").unwrap(),
            mailbox: "fingerprint".to_owned(),
            label: "Private topic".to_owned(),
            expires: 1234,
            slots: vec![crate::CalendarSlot {
                start: 1000,
                end: 1600,
                before: 300,
                after: 0,
            }],
        };
        round_trip(&Query::CalendarHolds);
        round_trip(&Response::CalendarHolds(vec![hold.clone()]));
        let command = Command::HoldCalendarTimes {
            hold: Box::new(hold.clone()),
            zone: "Europe/London".to_owned(),
        };
        round_trip(&command);
        let log = format!("{command:?}");
        assert!(!log.contains("Private topic") && !log.contains("ada@example.org"));
        round_trip(&Command::ChooseCalendarTime {
            expected: Box::new(hold.clone()),
            start: 1000,
            zone: "UTC".to_owned(),
        });
        round_trip(&Command::ReleaseCalendarTimes {
            expected: Box::new(hold),
        });
    }

    #[test]
    fn calendar_queries_commands_and_events_round_trip() {
        use crate::{
            Calendar, CalendarEvent, CalendarEventDraft, CalendarEventId, CalendarId, CalendarKind,
            CalendarOccurrence, EventOverride, EventReminder, EventStatus, EventTime, EventZone,
            KeywordHue,
        };
        let time = EventTime {
            seconds: 1_767_600_000,
            zone: EventZone::Named("Europe/Berlin".to_owned()),
            all_day: false,
        };
        let calendar = Calendar {
            id: CalendarId::new(3),
            name: "Personal".to_owned(),
            color: KeywordHue::Blue,
            kind: CalendarKind::Local,
            account: None,
            enabled: true,
            read_only: false,
        };
        let event = CalendarEvent {
            schedule: None,
            transparent: false,
            id: CalendarEventId::new(9),
            calendar: calendar.id,
            uid: "fluxmail-1@fluxmail".to_owned(),
            summary: "Standup".to_owned(),
            description: Some("Daily sync".to_owned()),
            location: Some("Room 1".to_owned()),
            start: time.clone(),
            end: EventTime {
                seconds: time.seconds + 1800,
                ..time.clone()
            },
            recurrence: Some("FREQ=WEEKLY;BYDAY=MO,TU".to_owned()),
            exdates: vec![time.clone()],
            overrides: vec![EventOverride {
                transparent: None,
                recurrence_id: time.clone(),
                start: None,
                end: None,
                summary: Some("Moved".to_owned()),
                location: None,
                description: None,
                reminders: None,
                cancelled: false,
                attendees: Vec::new(),
                replace_attendees: false,
                inherit_answers: true,
                invited_addresses: vec!["ada@example.org".to_owned()],
                message: Some(MessageId::new(5)),
            }],
            status: EventStatus::Confirmed,
            organizer: None,
            attendees: Vec::new(),
            reminders: vec![EventReminder { minutes_before: 10 }],
            message: Some(MessageId::new(4)),
            created: 1,
            updated: 2,
        };
        let mut old = serde_json::to_value(event.overrides.first().unwrap()).unwrap();
        old.as_object_mut().unwrap().remove("invited_addresses");
        old.as_object_mut().unwrap().remove("inherit_answers");
        let restored: EventOverride = serde_json::from_value(old).unwrap();
        assert!(restored.invited_addresses.is_empty());
        assert!(!restored.replace_attendees);
        assert!(!restored.inherit_answers);
        assert_eq!(restored.message, Some(MessageId::new(5)));
        round_trip(&EventOverride {
            replace_attendees: true,
            ..restored
        });
        round_trip(&Query::Calendars);
        round_trip(&Query::CalendarEvents {
            from: 0,
            to: 10,
            zone: Some("Europe/Berlin".to_owned()),
        });
        round_trip(&Query::CalendarEvent { id: event.id });
        round_trip(&Query::CalendarOrganizer {
            account: AccountId::new(2),
            event: event.id,
            instance: time.seconds,
        });
        round_trip(&Response::CalendarOrganizer(None));
        round_trip(&Response::CalendarOrganizer(Some(IdentityId::new(5))));
        let meeting = crate::CalendarMeetingReview {
            account: AccountId::new(2),
            event: event.id,
            instance: time.seconds,
            identity: IdentityId::new(5),
            sequence: 2,
            version: [1; 32],
            state: crate::CalendarMeetingState::Ready,
        };
        round_trip(&Query::CalendarMeetingReview {
            account: meeting.account,
            event: meeting.event,
            instance: meeting.instance,
        });
        round_trip(&Response::CalendarMeetingReview(Some(meeting.clone())));
        for change in [
            crate::CalendarMeetingChange::Update {
                start: time.seconds,
                end: time.seconds + 3600,
                location: Some("Meeting room".to_owned()),
            },
            crate::CalendarMeetingChange::Cancel,
        ] {
            let command = Command::ReviseCalendarMeeting {
                expected: Box::new(meeting.clone()),
                change,
            };
            assert!(!format!("{command:?}").contains("Meeting room"));
            round_trip(&command);
        }
        assert!(
            serde_json::from_str::<crate::CalendarMeetingChange>(
                r#"{"Update":{"start":0,"end":1,"attendees":["unreviewed@example.org"]}}"#
            )
            .is_err()
        );
        round_trip(&Query::CalendarReminder {
            token: "notice".to_owned(),
        });
        round_trip(&Response::CalendarReminder(None));
        round_trip(&Response::Calendars(vec![calendar.clone()]));
        let occurrence = CalendarOccurrence {
            transparent: false,
            event: event.id,
            calendar: calendar.id,
            uid: event.uid.clone(),
            summary: event.summary.clone(),
            description: event.description.clone(),
            location: event.location.clone(),
            start: time.seconds,
            end: time.seconds + 1800,
            all_day: false,
            recurring: true,
            instance: time.seconds,
            status: event.status,
            organizer: None,
            attendees: Vec::new(),
            message: event.message,
            reminders: Vec::new(),
        };
        round_trip(&Response::CalendarEvents(vec![occurrence.clone()]));
        for include_location in [false, true] {
            round_trip(&Query::CalendarShare {
                occurrence: Box::new(occurrence.clone()),
                zone: Some("Europe/Berlin".to_owned()),
                include_location,
            });
        }
        round_trip(&Response::CalendarShare(crate::Bytes(
            b"BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".to_vec(),
        )));
        for scope in [
            crate::CalendarReplyScope::Occurrence,
            crate::CalendarReplyScope::Series {
                message: MessageId::new(4),
            },
        ] {
            round_trip(&Command::RespondToCalendarInvitation {
                occurrence: Box::new(occurrence.clone()),
                zone: Some("Europe/Berlin".to_owned()),
                scope,
                response: InvitationResponse::Tentative,
            });
        }
        round_trip(&Query::CalendarRepeatPreview {
            pattern: Box::new(crate::CalendarPattern {
                start: event.start.clone(),
                end: event.end.clone(),
                rule: "FREQ=MONTHLY;BYDAY=-1FR".to_owned(),
                exdates: vec![],
                exceptions: vec![crate::PatternException {
                    instance: event.start.clone(),
                    start: None,
                    end: None,
                    cancelled: true,
                }],
            }),
            zone: "Europe/London".to_owned(),
            from: event.start.seconds,
        });
        round_trip(&Response::CalendarRepeatPreview(vec![
            crate::CalendarPreviewTime {
                start: event.start.seconds,
                end: event.end.seconds,
                all_day: false,
            },
        ]));
        let source = crate::ScheduleSource::Named("Team rota".to_owned());
        let data = Bytes(b"BEGIN:VCALENDAR".to_vec());
        round_trip(&Query::CalendarSchedule {
            calendar: calendar.id,
            source: source.clone(),
            data: data.clone(),
        });
        round_trip(&Response::CalendarSchedule(crate::CalendarSchedule {
            entries: vec![crate::ScheduleChange {
                previous: None,
                incoming: Box::new(event.clone()),
            }],
            ..Default::default()
        }));
        round_trip(&Command::ApplyCalendarSchedule {
            calendar: calendar.id,
            source,
            data,
            revision: "revision".into(),
            selected: vec![event.uid.clone()],
        });
        round_trip(&Response::CalendarEvent(Some(Box::new(event.clone()))));
        let draft = CalendarEventDraft {
            transparent: None,
            id: Some(event.id),
            recurrence_id: None,
            calendar: calendar.id,
            summary: event.summary.clone(),
            description: None,
            location: None,
            start: time.clone(),
            end: None,
            recurrence: None,
            exdates: Vec::new(),
            overrides: Vec::new(),
            reminders: Vec::new(),
            attendees: Vec::new(),
            message: None,
        };
        for command in [
            Command::SaveCalendar {
                id: None,
                name: "Personal".to_owned(),
                color: KeywordHue::Blue,
                enabled: true,
            },
            Command::SaveCalendar {
                id: Some(calendar.id),
                name: "Personal".to_owned(),
                color: KeywordHue::Green,
                enabled: false,
            },
            Command::DeleteCalendar { id: calendar.id },
            Command::SaveCalendarEvent {
                draft: draft.clone(),
            },
            Command::DeleteCalendarEvent {
                id: event.id,
                recurrence_id: Some(time.clone()),
            },
            Command::UndoCalendarDeletion {
                calendar: calendar.id,
                id: event.id,
                uid: event.uid.clone(),
            },
            Command::SnoozeCalendarReminder {
                token: "notice".to_owned(),
                minutes: 5,
            },
        ] {
            round_trip(&command);
        }
        round_trip(&Event::CalendarsChanged);
        round_trip(&Event::CalendarEventsChanged);
        round_trip(&Event::CalendarReminder {
            token: Some("notice".to_owned()),
            event: event.id,
            calendar: calendar.id,
            occurrence: time.seconds,
            start: time.seconds,
            end: time.seconds + 3600,
            all_day: false,
            minutes_before: 10,
            summary: "Standup".to_owned(),
            location: Some("Room 1".to_owned()),
        });
        let old: Event = serde_json::from_str(
            r#"{"type":"calendar_reminder","data":{"event":1,"calendar":3,"occurrence":100,"minutes_before":10,"summary":"Standup","location":null}}"#,
        )
        .unwrap();
        assert!(matches!(
            old,
            Event::CalendarReminder {
                token: None,
                end: 0,
                ..
            }
        ));
        // A calendar command without optional fields reads them as absent.
        let command: Command =
            serde_json::from_str(r#"{"type":"save_calendar_event","data":{"draft":{"calendar":3,"summary":"Lunch","start":{"seconds":1,"zone":"utc","all_day":false}}}}"#)
                .unwrap();
        assert!(matches!(command, Command::SaveCalendarEvent { .. }));
    }

    #[test]
    fn quoting_remote_content_and_abuse_reports_round_trip() {
        let rule = RemoteContentRule::Domain("example.org".to_owned());
        round_trip(&Query::QuotedDraft {
            request: QuoteRequest {
                message: MessageId::new(9),
                kind: QuoteKind::ReplyAll,
                compose: ComposeId(12),
                identity: Some(IdentityId::new(2)),
                signature_identity: Some(IdentityId::new(3)),
                style: QuoteStyle {
                    attribution: "On {date}, {name} wrote:".to_owned(),
                    forward_banner: "---------- Forwarded message ----------".to_owned(),
                    labels: QuoteLabels {
                        from: "From".to_owned(),
                        date: "Date".to_owned(),
                        subject: "Subject".to_owned(),
                        to: "To".to_owned(),
                        cc: "Cc".to_owned(),
                    },
                    utc_offset_minutes: 480,
                },
            },
        });
        round_trip(&Query::RemoteContentRules);
        round_trip(&Response::QuotedDraft {
            draft: draft(),
            unsigned: Some(crate::QuotedBody {
                text: "\n\n> quoted".to_owned(),
                html: "<p><br></p><blockquote type=\"cite\">quoted</blockquote>".to_owned(),
            }),
        });
        for source in [
            crate::DraftSource::Message(MessageId::new(9)),
            crate::DraftSource::Outbox(crate::OutboxId::new(4)),
        ] {
            round_trip(&Query::EditableDraft {
                source,
                compose: ComposeId(12),
            });
        }
        round_trip(&Response::EditableDraft(Box::new(crate::EditableDraft {
            draft: draft(),
            text: "Hello".to_owned(),
            html: Some("<p>Hello</p>".to_owned()),
            replaces: Some(MessageId::new(9)),
            unsigned: Some(crate::QuotedBody {
                text: "> Hi".to_owned(),
                html: "<blockquote>Hi</blockquote>".to_owned(),
            }),
            schedule: Some(crate::ScheduledSend {
                at: 1_900_000_000,
                server_hold: true,
            }),
        })));
        round_trip(&Response::RemoteContentRules(vec![
            rule.clone(),
            RemoteContentRule::Sender("bob@example.org".to_owned()),
        ]));
        round_trip(&Command::AllowRemoteContent { rule: rule.clone() });
        round_trip(&Command::RevokeRemoteContent { rule: rule.clone() });
        round_trip(&Command::ReportAbuse {
            message: MessageId::new(9),
            kind: AbuseKind::Fraud,
            to: Some(address()),
            comment: Some("phishing".to_owned()),
        });
        round_trip(&Event::RemoteContentRulesChanged(vec![rule]));
        round_trip(&Query::KeywordColors {
            account: AccountId::new(1),
        });
        round_trip(&Response::KeywordColors(vec![crate::KeywordColor {
            keyword: "Red category".to_owned(),
            color: crate::KeywordHue::DarkCranberry,
        }]));
        round_trip(&Command::SetFocused {
            messages: vec![MessageId::new(9)],
            focused: false,
        });
        round_trip(&Command::SetKeywordColor {
            account: AccountId::new(1),
            keyword: "Red category".to_owned(),
            color: crate::KeywordHue::Red,
        });
        let saved = SavedSearch {
            id: SavedSearchId::new(4),
            name: "Unread invoices".to_owned(),
            search: Search {
                scope: SearchScope::Role(MailboxRole::Inbox),
                criteria: SearchCriteria {
                    text: Some("invoice".to_owned()),
                    unread: Some(true),
                    attachment_type: Some("application/pdf".to_owned()),
                    tag: Some(TagId::new(3)),
                    ..SearchCriteria::default()
                },
                remote: false,
                limit: 50,
                cursor: None,
            },
        };
        round_trip(&Query::SavedSearches);
        round_trip(&Response::SavedSearches(vec![saved.clone()]));
        round_trip(&Command::AddSavedSearch {
            name: saved.name.clone(),
            search: saved.search.clone(),
        });
        round_trip(&Command::UpdateSavedSearch {
            id: saved.id,
            name: saved.name.clone(),
            search: saved.search.clone(),
        });
        round_trip(&Command::RemoveSavedSearch { id: saved.id });
        round_trip(&Event::SavedSearchesChanged(vec![saved]));
        let tag = Tag {
            id: TagId::new(3),
            name: "Design".to_owned(),
            color: KeywordHue::Purple,
        };
        round_trip(&Query::Tags);
        round_trip(&Response::Tags(vec![tag.clone()]));
        round_trip(&Command::AddTag {
            name: tag.name.clone(),
            color: tag.color,
        });
        round_trip(&Command::UpdateTag {
            id: tag.id,
            name: "设计".to_owned(),
            color: KeywordHue::Teal,
        });
        round_trip(&Command::RemoveTag { id: tag.id });
        round_trip(&Command::SetTags {
            messages: vec![MessageId::new(9)],
            add: vec![tag.id],
            remove: Vec::new(),
        });
        round_trip(&Event::TagsChanged(vec![tag]));
        for view in [
            MailView::Everything,
            MailView::Starred,
            MailView::Important,
            MailView::Snoozed,
            MailView::Reminders,
            MailView::Category(MailCategory::Primary),
            MailView::Category(MailCategory::Forums),
            MailView::Tag(TagId::new(3)),
            MailView::Pinned,
            MailView::SetAside,
            MailView::Screened,
        ] {
            round_trip(&Query::Messages {
                scope: MessageScope::View(view),
                before: None,
                limit: 50,
            });
        }
        assert_eq!(
            serde_json::to_value(MessageScope::View(MailView::Category(MailCategory::Social)))
                .unwrap(),
            serde_json::json!({ "type": "view", "data": { "type": "category", "data": "social" } })
        );
        round_trip(&Query::Keyservers);
        round_trip(&Query::KeyPublications);
        let published = KeyPublication {
            key: KeyId::new(1),
            target: KeyPublishTarget::Keyserver {
                url: "https://keys.openpgp.org".to_owned(),
            },
            state: KeyPublicationState::Uploaded {
                token: "tok".to_owned(),
                addresses: vec![AddressVerification {
                    address: "ada@example.com".to_owned(),
                    status: VerificationStatus::Pending,
                }],
            },
            updated: 1_764_547_200,
        };
        round_trip(&Response::Keyservers(vec![Keyserver {
            url: "https://keys.example.org".to_owned(),
            protocol: KeyserverProtocol::Hkp,
        }]));
        round_trip(&Response::KeyPublications(vec![
            published.clone(),
            KeyPublication {
                target: KeyPublishTarget::WebKeyDirectory { address: address() },
                state: KeyPublicationState::AwaitingConfirmation {
                    submission: address(),
                },
                ..published.clone()
            },
        ]));
        round_trip(&Command::SetKeyservers {
            servers: vec![Keyserver {
                url: "https://keys.openpgp.org".to_owned(),
                protocol: KeyserverProtocol::Vks,
            }],
        });
        round_trip(&Command::PublishKey {
            key: KeyId::new(1),
            target: published.target.clone(),
        });
        round_trip(&Event::KeyserversChanged(Vec::new()));
        round_trip(&Event::KeyPublicationsChanged(vec![published]));
        round_trip(&Command::SendMessage {
            draft: Draft {
                expected_sender: Some("ada@example.org".into()),
                expected_mailbox: Some("reviewed-mailbox".into()),
                attachments: vec![NewAttachment {
                    name: "original.eml".to_owned(),
                    mime_type: "message/rfc822".to_owned(),
                    content_id: None,
                    content: AttachmentContent::Message(MessageId::new(9)),
                }],
                ..draft()
            },
            replaces: None,
        });
        // An identity stored before signature positions existed signs below.
        let mut json = serde_json::to_value(identity()).unwrap();
        json.as_object_mut().unwrap().remove("signature_position");
        assert_eq!(
            serde_json::from_value::<Identity>(json)
                .unwrap()
                .signature_position,
            crate::SignaturePosition::Below
        );
    }

    #[test]
    fn a_folder_made_by_an_older_client_has_no_role() {
        let command: Command = serde_json::from_str(
            r#"{"type":"create_mailbox","data":{"account":1,"parent":null,"name":"Receipts"}}"#,
        )
        .unwrap();
        assert_eq!(
            command,
            Command::CreateMailbox {
                account: AccountId::new(1),
                parent: None,
                name: "Receipts".to_owned(),
                role: None,
            }
        );
    }

    #[test]
    fn direct_reply_activity_and_reviewed_timing_round_trip() {
        let original = MessageId::new(2);
        let evidence = crate::ReplyActivity {
            source: crate::ReplySource::Original(original),
            parent: Some("ticket@example.org".to_owned()),
            account: AccountId::new(1),
            comparable: true,
            history_gap: None,
            sent_elsewhere: vec![],
            queued: vec![OutboxId::new(5)],
            sent: vec![crate::SentReply {
                id: MessageId::new(4),
                mailbox: MailboxId::new(3),
                date: 100,
            }],
        };
        for source in [
            evidence.source,
            crate::ReplySource::SavedDraft(MessageId::new(3)),
        ] {
            round_trip(&Query::ReplyActivity { source });
        }
        round_trip(&Response::ReplyActivity(evidence.clone()));
        let legacy = serde_json::to_value(&evidence).unwrap();
        assert!(legacy.get("history_gap").is_none());
        assert!(legacy.get("sent_elsewhere").is_none());
        assert_eq!(
            serde_json::from_value::<crate::ReplyActivity>(legacy).unwrap(),
            evidence
        );
        round_trip(&Response::ReplyActivity(crate::ReplyActivity {
            comparable: false,
            history_gap: Some(crate::ReplyHistoryGap::OlderMessages),
            sent_elsewhere: vec![OutboxId::new(7)],
            ..evidence.clone()
        }));
        for timing in [
            crate::ReplyTiming::Now,
            crate::ReplyTiming::WithUndo { seconds: 15 },
            crate::ReplyTiming::Later {
                at: 210,
                server_hold: true,
            },
        ] {
            round_trip(&Command::SendReviewedReply {
                draft: Draft {
                    reply_of: Some(original),
                    ..draft()
                },
                replaces: None,
                timing,
                reviewed: Box::new(evidence.clone()),
            });
        }
    }

    #[test]
    fn templates_reminders_and_retention_round_trip() {
        use crate::{Correspondent, MergeRow, RetentionAction, TemplateDraft};
        use std::collections::BTreeMap;

        let ada = Correspondent {
            name: Some("Ada".to_owned()),
            address: "ada@example.com".to_owned(),
        };
        let template = Template {
            id: TemplateId::new(3),
            name: "Invoice reminder".to_owned(),
            draft: TemplateDraft {
                identity: Some(IdentityId::new(2)),
                to: vec![ada.clone()],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Invoice {{number}}".to_owned(),
                text: Some("Hello {{name}}".to_owned()),
                html: Some("<p>Hello {{name}}</p>".to_owned()),
                attachments: vec![NewAttachment {
                    name: "terms.txt".to_owned(),
                    mime_type: "text/plain".to_owned(),
                    content_id: None,
                    content: AttachmentContent::Bytes(Bytes::from(b"terms".to_vec())),
                }],
            },
        };
        let values: BTreeMap<String, String> = [("name".to_owned(), "Ada".to_owned())]
            .into_iter()
            .collect();
        let request = TemplateRequest {
            template: template.id,
            expected_template: None,
            account: AccountId::new(1),
            compose: ComposeId(7),
            identity: None,
            values: values.clone(),
        };
        round_trip(&Query::Templates);
        round_trip(&Response::Templates(vec![template.clone()]));
        round_trip(&Query::TemplateDraft {
            request: request.clone(),
        });
        round_trip(&Query::TemplateDraft {
            request: TemplateRequest {
                expected_template: Some(template.draft.merge_text_fingerprint()),
                ..request.clone()
            },
        });
        round_trip(&Response::TemplateDraft(draft()));
        round_trip(&Command::AddTemplate {
            name: template.name.clone(),
            draft: template.draft.clone(),
        });
        round_trip(&Command::UpdateTemplate {
            id: template.id,
            name: template.name.clone(),
            draft: template.draft.clone(),
        });
        round_trip(&Command::RemoveTemplate { id: template.id });
        let merge = crate::MergeRequest {
            template: template.id,
            expected_template: None,
            checked_attachments: template.draft.attachments.clone(),
            account: AccountId::new(1),
            identity: Some(IdentityId::new(2)),
            expected_sender: Some("ada@example.org".into()),
            expected_mailbox: None,
            compose: ComposeId(100),
            rows: vec![MergeRow {
                to: ada,
                values,
                personal_file: None,
            }],
        };
        let legacy = Command::SendMerge {
            request: merge.clone(),
            receipt: None,
        };
        round_trip(&legacy);
        assert!(
            !serde_json::to_string(&legacy)
                .unwrap()
                .contains("\"expected_template\"")
        );
        assert!(
            !serde_json::to_string(&legacy)
                .unwrap()
                .contains("\"receipt\"")
        );
        let token = Bytes(vec![5; MergeRequest::RECEIPT_BYTES]);
        round_trip(&Command::SendMerge {
            request: crate::MergeRequest {
                expected_template: Some(template.draft.merge_text_fingerprint()),
                expected_mailbox: Some("reviewed-mailbox".into()),
                ..merge.clone()
            },
            receipt: Some(token.clone()),
        });
        round_trip(&Event::MergeQueued {
            receipt: token.clone(),
            account: merge.account,
            identity: merge.identity,
            first: merge.compose,
            rows: 1,
            queued: vec![OutboxId::new(71)],
        });
        let scope = crate::ContactScope::Group(ContactId::new(8));
        let lookup = Query::ContactMergeReview {
            source: crate::ContactMergeSource {
                account: merge.account,
                identity: IdentityId::new(2),
                sender: "ada@example.org".into(),
                scope: scope.clone(),
            },
        };
        round_trip(&lookup);
        assert!(!format!("{lookup:?}").contains("ada@"));
        let expected = Bytes(vec![7; 32]);
        let result = Response::ContactMergeReview(crate::ContactMergeReview {
            group_name: Some("Private".into()),
            people: Vec::new(),
            excluded: 2,
            unresolved: 1,
            version: expected.clone(),
        });
        round_trip(&result);
        assert!(!format!("{result:?}").contains("Private"));
        let command = Command::SendContactMerge {
            request: merge,
            receipt: Some(token),
            selection: Box::new(crate::ContactMergeSelection {
                scope,
                expected,
                ids: vec![ContactId::new(1)],
                columns: BTreeMap::from([("name".into(), crate::ContactMergeField::Name)]),
                subject: template.draft.subject.clone(),
                text: template.draft.text.clone(),
                html: template.draft.html.clone(),
            }),
        };
        round_trip(&command);
        assert!(!format!("{command:?}").contains("ada@"));
        round_trip(&Event::TemplatesChanged(vec![template]));
        // A request without values or identity, as an older client writes it.
        let bare: TemplateRequest =
            serde_json::from_str(r#"{"template":3,"account":1,"compose":7}"#).unwrap();
        assert_eq!(bare.identity, None);
        assert!(bare.values.is_empty());
        let older: crate::MergeRequest =
            serde_json::from_str(r#"{"template":3,"account":1,"compose":7,"rows":[]}"#).unwrap();
        assert_eq!(older.expected_sender, None);
        let older = serde_json::to_value(draft()).unwrap();
        assert!(older.get("expected_sender").is_none());
        assert_eq!(
            serde_json::from_value::<Draft>(older)
                .unwrap()
                .expected_sender,
            None
        );

        let reminder = ReplyReminder {
            message: MessageId::new(9),
            account: AccountId::new(1),
            due: 1_764_547_200,
            fired: false,
        };
        round_trip(&Query::ReplyReminders);
        round_trip(&Response::ReplyReminders(vec![reminder]));
        round_trip(&Command::SetReplyReminder {
            message: reminder.message,
            due: reminder.due,
        });
        round_trip(&Command::CancelReplyReminder {
            message: reminder.message,
        });
        round_trip(&Event::ReplyRemindersChanged(vec![reminder]));
        round_trip(&Event::FollowUpNeeded {
            messages: vec![reminder.message],
        });

        let policy = RetentionPolicy {
            mailbox: MailboxId::new(4),
            older_than_days: 90,
            action: RetentionAction::Archive,
            archive: Some(MailboxId::new(5)),
            only_read: true,
            skip_flagged: true,
        };
        round_trip(&Query::RetentionPolicies);
        round_trip(&Response::RetentionPolicies(vec![policy]));
        round_trip(&Command::SetRetention { policy });
        round_trip(&Command::RemoveRetention {
            mailbox: policy.mailbox,
        });
        round_trip(&Event::RetentionChanged(vec![policy]));
        assert_eq!(
            serde_json::to_string(&RetentionAction::Delete).unwrap(),
            r#""delete""#
        );
    }

    #[test]
    fn transfer_queries_commands_and_events_round_trip_through_json() {
        use crate::{
            ArchiveFormat, BackupExport, ExportFilter, ExportProgress, ExportReport, ExportRequest,
            ExportSource, MailboxNotify, NewMailSettings, RestoreReport,
        };

        let mailbox = MailboxId::new(3);
        let account = AccountId::new(1);
        for source in [
            ExportSource::Mailbox(mailbox),
            ExportSource::Account(account),
        ] {
            round_trip(&Query::ExportMail(ExportRequest {
                source,
                filter: ExportFilter::default(),
                format: ArchiveFormat::Maildir,
                server: true,
                path: "/tmp/inbox".to_owned(),
            }));
        }
        round_trip(&Command::StopExport {
            path: "/tmp/inbox".to_owned(),
        });
        round_trip(&Query::ExportAccount {
            account,
            format: ArchiveFormat::Mbox,
            path: "/tmp/ada".to_owned(),
        });
        for scope in [
            crate::ArchiveScope::Account(account),
            crate::ArchiveScope::Mailbox {
                mailbox,
                filter: crate::ArchiveFilter::Unread,
            },
            crate::ArchiveScope::Messages(vec![MessageId::new(8), MessageId::new(2)]),
        ] {
            round_trip(&Query::ExportArchive {
                scope,
                format: ArchiveFormat::Mbox,
                source: crate::ArchiveSource::LocalOnly,
                path: "/tmp/ada.mbox".to_owned(),
            });
        }
        round_trip(&Response::ExportArchive(ExportReport::default()));
        round_trip(&Event::ExportProgress(ExportProgress {
            path: "/tmp/inbox".to_owned(),
            done: 2,
            total: 9,
        }));
        round_trip(&Query::ExportBackup {
            secret_key_passphrase: Some("correct horse".to_owned()),
        });
        round_trip(&Query::NewMailSettings);
        round_trip(&Response::ExportMail(ExportReport {
            folders: 2,
            messages: 9,
            bytes: 1234,
            ..ExportReport::default()
        }));
        round_trip(&Response::ExportBackup(BackupExport {
            data: Bytes(b"{}".to_vec()),
            issues: Vec::new(),
        }));
        round_trip(&Response::NewMailSettings(NewMailSettings::default()));
        round_trip(&Command::ImportMaildir {
            mailbox,
            path: "/tmp/inbox".to_owned(),
        });
        round_trip(&Command::ImportMaildirTree {
            account,
            path: "/tmp/ada".to_owned(),
        });
        round_trip(&Command::ImportMailTracked {
            request: Bytes(vec![7; crate::ImportReport::REQUEST_BYTES]),
            source: crate::MailImportSource::MaildirTree {
                account,
                path: "/tmp/ada".to_owned(),
            },
            checks: Vec::new(),
        });
        round_trip(&Command::RetryMailImport {
            source: crate::MailImportSource::Maildir {
                mailbox,
                path: "/tmp/inbox".to_owned(),
            },
            checks: vec![crate::ImportCheck {
                position: 2,
                mailbox,
                message: MessageId::new(10),
            }],
        });
        round_trip(&Command::RestoreBackup {
            data: Bytes(b"{}".to_vec()),
            secret_key_passphrase: None,
        });
        round_trip(&Command::RestoreBackupTracked {
            request: Bytes(vec![9; RestoreReport::REQUEST_BYTES]),
            data: Bytes(b"{}".to_vec()),
            secret_key_passphrase: None,
        });
        round_trip(&Command::SetMailboxNotify {
            mailbox,
            notify: Some(true),
        });
        round_trip(&Command::SetMailboxNotify {
            mailbox,
            notify: None,
        });
        round_trip(&Command::SetVipSenders {
            addresses: vec![EmailAddress::parse("boss@example.com").unwrap()],
        });
        round_trip(&Command::CheckSenderLogo {
            message: MessageId::new(7),
        });
        round_trip(&Command::FetchSiteIcon {
            domain: "github.com".to_owned(),
        });
        round_trip(&Command::SetSiteIcons { enabled: true });
        round_trip(&Response::SiteIcons(vec![DomainIcon {
            domain: "github.com".to_owned(),
            icon: crate::SiteIcon {
                media_type: "image/png".to_owned(),
                data: Bytes(b"\x89PNG".to_vec()),
            },
        }]));
        round_trip(&Event::SiteIconChanged {
            domain: "github.com".to_owned(),
            icon: None,
        });
        round_trip(&Event::SenderLogoChanged {
            domain: "example.org".to_owned(),
            logo: None,
        });
        round_trip(&Event::BackupRestored(RestoreReport::default()));
        round_trip(&Query::SettingsEdited {
            state: None,
            left_out: Vec::new(),
        });
        round_trip(&Query::MergeSettings {
            cloud: Some(Bytes(b"{}".to_vec())),
            state: None,
            left_out: vec![EmailAddress::parse("ada@example.com").unwrap()],
            remove: Vec::new(),
        });
        round_trip(&Response::SettingsEdited(true));
        round_trip(&Response::MergeSettings(crate::SettingsMerge {
            data: Bytes(b"{}".to_vec()),
            changed: true,
            offered: vec![EmailAddress::parse("ada@example.com").unwrap()],
            withdrawn: Vec::new(),
        }));
        round_trip(&Command::ApplySettings {
            data: Bytes(b"{}".to_vec()),
            state: Some(Bytes(b"{}".to_vec())),
            left_out: Vec::new(),
            add: vec![EmailAddress::parse("ada@example.com").unwrap()],
        });
        round_trip(&Event::SettingsApplied(crate::SettingsApplied {
            state: Bytes(b"{}".to_vec()),
            unfinished: true,
        }));
        round_trip(&Event::MailImported(crate::ImportReport {
            request: None,
            local_inbox: None,
            account,
            mailbox: Some(mailbox),
            stored: 2,
            skipped: 1,
            left_out: 1,
            unconfirmed: 1,
            checks: Vec::new(),
            failure: None,
        }));
        round_trip(&Event::NewMailSettingsChanged(NewMailSettings {
            folders: vec![MailboxNotify {
                mailbox,
                notify: true,
            }],
            vip: Vec::new(),
        }));
    }

    #[test]
    fn screening_marks_and_sender_groups_round_trip() {
        use crate::{
            ScreenedSender, SenderDecision, SenderGroup, SenderGroupCursor, SenderGrouping,
            SenderPolicies,
        };
        let policies = SenderPolicies {
            screening: true,
            accepted: vec!["ada@example.com".to_owned()],
            blocked: vec!["spam@example.org".to_owned()],
        };
        round_trip(&Query::SenderGroups {
            scope: MessageScope::Role(MailboxRole::Inbox),
            by: SenderGrouping::Domain,
            before: Some(SenderGroupCursor {
                date: 5,
                message: MessageId::new(9),
            }),
            limit: 20,
        });
        round_trip(&Query::SenderPolicies);
        round_trip(&Query::ScreenedSenders);
        let after = Some(crate::CorrespondenceCursor {
            date: 5,
            id: MessageId::new(9),
        });
        for pick in [
            crate::ScopePick::All,
            crate::ScopePick::Pinned,
            crate::ScopePick::Group {
                by: SenderGrouping::Sender,
                key: "ada@example.com".to_owned(),
            },
        ] {
            round_trip(&Query::ScopePage(crate::ScopePageRequest {
                scope: MessageScope::Role(MailboxRole::Inbox),
                pick,
                after,
                limit: 20,
                counted: true,
            }));
        }
        round_trip(&Query::SenderCopies(crate::SenderCopies {
            senders: vec!["ada@example.com".to_owned()],
            role: MailboxRole::Inbox,
            after,
            limit: 20,
        }));
        round_trip(&Response::ScopePage(crate::ScopePage {
            messages: vec![summary()],
            next: after,
            counts: Some(crate::ScopeCounts {
                total: 3,
                unread: 1,
                highest: Some(MessageId::new(9)),
            }),
        }));
        round_trip(&Response::SenderCopies(crate::CorrespondencePage {
            messages: vec![summary()],
            next: None,
        }));
        round_trip(&Response::SenderGroups(vec![SenderGroup {
            key: "example.org".to_owned(),
            name: "example.org".to_owned(),
            total: 3,
            unread: 1,
            highest: MessageId::new(9),
            latest: summary(),
        }]));
        round_trip(&Response::SenderPolicies(policies.clone()));
        round_trip(&Response::ScreenedSenders(vec![ScreenedSender {
            address: "bob@example.org".to_owned(),
            name: "Bob".to_owned(),
            count: 2,
            latest: summary(),
        }]));
        let messages = vec![MessageId::new(9)];
        round_trip(&Command::SetPinned {
            messages: messages.clone(),
            pinned: true,
        });
        round_trip(&Command::SetAside {
            messages,
            aside: true,
        });
        round_trip(&Command::MuteThreads {
            threads: vec![ThreadId::new(4)],
            muted: true,
        });
        round_trip(&Command::SetSenderScreening { enabled: true });
        for decision in [SenderDecision::Accept, SenderDecision::Block] {
            round_trip(&Command::DecideSenders {
                senders: vec!["bob@example.org".to_owned()],
                decision,
            });
        }
        round_trip(&Command::ForgetSenders {
            senders: vec!["bob@example.org".to_owned()],
        });
        round_trip(&Event::SenderPoliciesChanged(policies));
        round_trip(&Event::ScreenedSendersChanged);
        round_trip(&Event::MessageMovesUndone(
            [
                crate::UndoOutcome::Undone,
                crate::UndoOutcome::Busy,
                crate::UndoOutcome::Refused(Failure::new(FailureKind::NotFound, "gone")),
            ]
            .map(|outcome| crate::UndoneMove {
                message: MessageId::new(1),
                outcome,
            })
            .to_vec(),
        ));
    }

    #[test]
    fn a_summary_without_the_local_marks_reads_as_unmarked() {
        let mut json = serde_json::to_value(summary()).unwrap();
        for name in ["pinned", "set_aside", "muted", "screening"] {
            assert!(json.as_object_mut().unwrap().remove(name).is_some());
        }
        let read: MessageSummary = serde_json::from_value(json).unwrap();
        assert!(!read.pinned && !read.set_aside && !read.muted);
        assert_eq!(read.screening, crate::Screening::Clear);
    }

    #[test]
    fn new_mail_with_nothing_marked_omits_the_lists_and_reads_without_them() {
        let event = Event::NewMail {
            account: AccountId::new(1),
            messages: vec![MessageId::new(2)],
            vip: Vec::new(),
            personal: Vec::new(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(
            !json.contains("vip") && !json.contains("personal"),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<Event>(&json).unwrap(), event);
        // An engine from before the lists existed sent none.
        let old = r#"{"type":"new_mail","data":{"account":1,"messages":[2]}}"#;
        assert_eq!(serde_json::from_str::<Event>(old).unwrap(), event);
    }
}
