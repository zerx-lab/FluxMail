//! Account drivers: what an account's worker thread runs the account with.
//!
//! The worker is protocol-blind. It holds one [`Driver`] per account, made
//! by [`connect`] from the account's [`ServerSettings`], and asks it to sync,
//! to answer [`Request`]s and, where the protocol can push, to listen. A
//! driver owns its connection, its protocol's way of syncing and the replay
//! of the operations the engine queued for the server (see [`crate::ops`]).
//!
//! Adding a protocol means filling the `connect`, `validate` and `verify`
//! functions of its file here, and the [`Driver`] it returns; the matches in
//! this module are the only places that name a protocol.

use std::ops::ControlFlow;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use fluxmail_proto::{
    AccountId, AclEntry, AclRights, Correspondent, EmailAddress, Event, Identity, IdentityFields,
    JmapAccount, KeywordColor, KeywordHue, MailboxId, MessageBody, MessageFlags, MessageId,
    MessageSummary, PartId, Quota, QuotaLimit, QuotaRoot, SearchCriteria, SearchSnippet,
    ServerSettings, SharingPrincipal, Vacation,
};

use crate::idle::IdleStop;
use crate::shared::{Abandon, Ctx, Locked, Shared};
use crate::{
    AddressBookSession, AttachmentListing, Error, MessageLocation, MessageRef, MessageText,
    RemoteError, RemoteErrorKind, ServerRule, Storage, StoredMailbox, ThreadLinks, cut, parse,
};

pub(crate) mod credentials;
pub(crate) mod gmail;
mod graph;
pub(crate) mod imap;
pub(crate) mod jmap;
mod pop3;
pub(crate) mod store;

/// What a round covers.
pub(crate) enum Scope {
    /// Everything: push, list the server's mailboxes, sync each.
    Full {
        /// Compare the flags of mailboxes whose status did not change too,
        /// on servers where a status cannot tell that a flag changed.
        flag_check: bool,
        /// Ask the server for arrivals beyond the newest stored UID even when
        /// `STATUS` and `SELECT` counters did not advance (for manual refresh
        /// against servers like QQ Mail whose `UIDNEXT` can lag).
        force_fetch: bool,
    },
    /// Push, then sync only these mailboxes (none: only push), leaving the
    /// mailbox list alone.
    Only(Vec<MailboxId>),
}

/// What a round calls between its steps, with the driver, so requests that
/// came in meanwhile are answered over the round's own connection. Breaking
/// ends the round there, successfully.
pub(crate) type Between<'a> = dyn FnMut(&mut dyn Serve) -> ControlFlow<()> + 'a;

/// How an account's listener waits for news on a connection of its own:
/// from login until the connection fails or `stop` ends it. It asks the
/// account's worker for syncs with [`Shared::request_mailbox`] and attaches
/// its connection to `stop` so that stopping interrupts a blocked call.
/// `Ok` also when there is nothing to listen on yet.
pub(crate) type Listen = fn(&Ctx<'_>, &IdleStop) -> Result<(), Error>;

/// What the engine asks of an account's server outside a round. Each
/// variant is answered with the [`Reply`] of the same name.
#[derive(Debug)]
pub(crate) enum Request {
    /// Cache the structures of messages of one IMAP mailbox in one round
    /// trip; answered with [`Reply::Structures`]. Never fetch a body, header or
    /// file as a fallback, or overwrite a newer source.
    Structures {
        remote: String,
        messages: Vec<StructureOf>,
    },
    /// A message's content. The driver keeps what it downloads: the whole
    /// message ([`BodyState::Complete`](crate::BodyState)) or, for one with
    /// heavy attachments, its text ([`BodyState::Partial`](crate::BodyState)).
    Body {
        id: MessageId,
        location: MessageLocation,
    },
    /// A message's raw RFC 5322 bytes; kept as the message's body.
    Source {
        id: MessageId,
        location: MessageLocation,
    },
    /// One part of a message, decoded.
    Part {
        id: MessageId,
        location: MessageLocation,
        part: PartId,
        /// Retention commits its own copy outside the ordinary cache budget.
        cache: bool,
    },
    /// The decoded bytes of one part from `offset`, at most `length` of
    /// them. A driver that can cut the range itself answers with
    /// [`Reply::Range`] and keeps no cache; one that cannot answers the
    /// whole part with [`Reply::Part`], as for [`Request::Part`].
    PartRange {
        id: MessageId,
        location: MessageLocation,
        part: PartId,
        offset: u64,
        length: u64,
    },
    /// Up to `count` messages older than the oldest stored one of the
    /// mailbox, stored and announced.
    Older { mailbox: MailboxId, count: u32 },
    /// Looks through up to `count` messages of the mailbox that are older
    /// than what is stored, and keeps what files they hold without storing
    /// them; answered with [`Reply::Archived`].
    Archive { mailbox: MailboxId, count: u32 },
    /// Stores the message of the mailbox that a [`Request::Archive`] found as
    /// `remote`; answered with [`Reply::Found`], empty when it is gone.
    OpenArchived { mailbox: MailboxId, remote: String },
    /// A page of the messages of the mailbox that match `criteria` on the
    /// server, stored here or not; answered with [`Reply::Listed`]. `page` is
    /// the token of the page, `None` for the first. This request and the two
    /// that read what it names store nothing.
    List {
        mailbox: MailboxId,
        criteria: SearchCriteria,
        page: Option<String>,
    },
    /// What the server says of messages a [`Request::List`] named; answered
    /// with [`Reply::Heads`].
    Heads {
        mailbox: MailboxId,
        ids: Vec<String>,
    },
    /// The bytes of a message a [`Request::List`] named; answered with
    /// [`Reply::Raw`].
    Raw { mailbox: MailboxId, id: String },
    /// The newest `limit` messages of each of `mailboxes` (all of one
    /// account) that match `criteria` on the server. Those not stored yet
    /// are stored and announced; every hit comes back as stored.
    Search {
        mailboxes: Vec<MailboxId>,
        criteria: SearchCriteria,
        limit: u32,
        /// Travels with the search across reconnects and folder boundaries.
        approval: Option<SearchApproval>,
    },
    /// The account's quotas.
    Quota,
    /// The account's quota roots with every limit they hold.
    QuotaRoots,
    /// The account's filter rules, as its server keeps them.
    Rules,
    /// Replaces the account's filter rules (see
    /// [`StoreSession::set_rules`]); answered with the rules as stored.
    SetRules(Vec<ServerRule>),
    /// The account's automatic reply.
    Vacation,
    /// Sets the account's automatic reply; answered with the reply as the
    /// server then has it.
    SetVacation(Vacation),
    /// Writes `identity` (bound to a server identity) to the server; answered
    /// with [`Reply::Done`].
    UpdateIdentity(Identity),
    /// The members of the conversations `links` (those of the stored
    /// members of one conversation) belong to that are not stored: the
    /// driver downloads and stores them, with their folders.
    Thread { links: Vec<ThreadLinks> },
    /// The access control list of a mailbox, by its server name.
    Acl { remote: String },
    /// What the server lets `identifier` have in a mailbox (`LISTRIGHTS`).
    AclRights { remote: String, identifier: String },
    /// Gives `identifier` the rights `rights` in a mailbox (`SETACL`).
    SetAcl {
        remote: String,
        identifier: String,
        rights: String,
    },
    /// Removes the entry of `identifier` from a mailbox's list
    /// (`DELETEACL`).
    DeleteAcl { remote: String, identifier: String },
    /// Sets the limits of a quota root (`SETQUOTA`); answered with
    /// [`Reply::Done`].
    SetQuota {
        root: String,
        limits: Vec<QuotaLimit>,
    },
    /// Makes a sending identity on the server; answered with
    /// [`Reply::Created`] holding the server's id for it.
    CreateIdentity(IdentityFields),
    /// Deletes the sending identity the server knows as `remote_id`;
    /// answered with [`Reply::Done`].
    DestroyIdentity { remote_id: String },
    /// The principals mailboxes can be shared with.
    Principals,
    /// Moves the messages (by their server ids) to the Focused tab or the
    /// Other tab; answered with [`Reply::Done`].
    SetFocused { remote: Vec<String>, focused: bool },
    /// The colors the server gives its keywords.
    KeywordColors,
    /// Gives a keyword a color on the server; answered with
    /// [`Reply::Done`].
    SetKeywordColor { keyword: String, color: KeywordHue },
}

/// A message whose structure is asked for, as it was when it was asked.
#[derive(Debug)]
pub(crate) struct StructureOf {
    pub(crate) id: MessageId,
    pub(crate) location: MessageLocation,
    pub(crate) generation: u64,
}

/// What became of a [`Request::Structures`].
#[derive(Debug)]
pub(crate) enum Structures {
    Answered {
        /// Whether the structure of any message was cached that was not
        /// before.
        stored: bool,
        /// The messages the server described.
        described: Vec<MessageId>,
        /// The messages that are where they were and yet were not described.
        omitted: Vec<MessageId>,
    },
    /// The server refused to describe the messages, over one of them or
    /// all. A refused login or mailbox is an error instead.
    Refused,
    /// The server cannot describe the messages at present (`[SERVERBUG]`,
    /// `[LIMIT]`), over one of them or all.
    PutOff,
    /// The server took the login and then hung up on the request: one of
    /// the messages may be more than it can handle.
    Dropped,
}

/// What became of a [`Request::Archive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Archived {
    /// There is more to look through.
    Advanced,
    /// The mailbox was looked through to its oldest message.
    Complete,
    /// The mailbox has to be synced first.
    Waiting,
    /// The account holds as many as [`ARCHIVE_LIMIT`](crate::ARCHIVE_LIMIT)
    /// allows.
    Full,
}

/// A message as its server describes it, read without storing it.
#[derive(Debug)]
pub(crate) struct RemoteHead {
    pub(crate) date: i64,
    pub(crate) from: Option<Correspondent>,
    pub(crate) flags: MessageFlags,
    /// `None` when only its text tells.
    pub(crate) has_attachments: Option<bool>,
}

/// What became of one message of a [`Request::Heads`].
#[derive(Debug)]
pub(crate) enum Head {
    Found(RemoteHead),
    /// Its folder holds it no more.
    Gone,
    /// It is there, and the server does not describe it.
    Unreadable,
}

/// The answer to a [`Request`].
#[derive(Debug)]
pub(crate) enum Reply {
    Archived(Archived),
    /// Names of messages, and the token of the next page.
    Listed(Vec<String>, Option<String>),
    /// One for each message asked for, in order.
    Heads(Vec<Head>),
    /// `None` when the message is gone.
    Raw(Option<Vec<u8>>),
    Body(Box<MessageBody>),
    Source(Vec<u8>),
    Part(Vec<u8>),
    /// Just the bytes a [`Request::PartRange`] asked for.
    Range(Vec<u8>),
    /// Done; there is nothing to return.
    Done,
    Structures(Structures),
    Found(Vec<MessageSummary>),
    /// Hits with the excerpts the server marked.
    Hits {
        found: Vec<MessageSummary>,
        snippets: Vec<SearchSnippet>,
    },
    Quotas(Vec<Quota>),
    QuotaRoots(Vec<QuotaRoot>),
    Rules(Vec<ServerRule>),
    Vacation(Vacation),
    Acl(Vec<AclEntry>),
    AclRights(AclRights),
    /// The id the server gave what a [`Request::CreateIdentity`] made.
    Created(String),
    Principals(Vec<SharingPrincipal>),
    KeywordColors(Vec<KeywordColor>),
}

impl Reply {
    /// The message content this answers a [`Request::Body`] with.
    pub(crate) fn body(self) -> Result<MessageBody, Error> {
        match self {
            Self::Body(body) => Ok(*body),
            other => Err(other.mismatch()),
        }
    }

    /// The raw message this answers a [`Request::Source`] with.
    pub(crate) fn source(self) -> Result<Vec<u8>, Error> {
        match self {
            Self::Source(raw) => Ok(raw),
            other => Err(other.mismatch()),
        }
    }

    /// The decoded part this answers a [`Request::Part`] with.
    pub(crate) fn part(self) -> Result<Vec<u8>, Error> {
        match self {
            Self::Part(data) => Ok(data),
            other => Err(other.mismatch()),
        }
    }

    /// The bytes of the range this answers a [`Request::PartRange`] with,
    /// cutting a whole part the driver could not cut itself.
    pub(crate) fn range(self, offset: u64, length: u64) -> Result<Vec<u8>, Error> {
        match self {
            Self::Range(data) => Ok(data),
            Self::Part(whole) => Ok(cut(whole, offset, length)),
            other => Err(other.mismatch()),
        }
    }

    /// What this answers a [`Request::Older`] with.
    pub(crate) fn done(self) -> Result<(), Error> {
        match self {
            Self::Done => Ok(()),
            other => Err(other.mismatch()),
        }
    }

    /// What this answers a [`Request::Archive`] with.
    pub(crate) fn archived(self) -> Result<Archived, Error> {
        match self {
            Self::Archived(outcome) => Ok(outcome),
            other => Err(other.mismatch()),
        }
    }

    /// The names this answers a [`Request::List`] with, and the token of the
    /// next page.
    pub(crate) fn listed(self) -> Result<(Vec<String>, Option<String>), Error> {
        match self {
            Self::Listed(ids, next) => Ok((ids, next)),
            other => Err(other.mismatch()),
        }
    }

    /// What this answers a [`Request::Heads`] with.
    pub(crate) fn heads(self) -> Result<Vec<Head>, Error> {
        match self {
            Self::Heads(heads) => Ok(heads),
            other => Err(other.mismatch()),
        }
    }

    /// The bytes this answers a [`Request::Raw`] with.
    pub(crate) fn raw(self) -> Result<Option<Vec<u8>>, Error> {
        match self {
            Self::Raw(raw) => Ok(raw),
            other => Err(other.mismatch()),
        }
    }

    /// What this answers a [`Request::Structures`] with.
    pub(crate) fn structures(self) -> Result<Structures, Error> {
        match self {
            Self::Structures(answer) => Ok(answer),
            other => Err(other.mismatch()),
        }
    }

    /// The hits, and the excerpts the server marked, this answers a
    /// [`Request::Search`] with.
    pub(crate) fn hits(self) -> Result<(Vec<MessageSummary>, Vec<SearchSnippet>), Error> {
        match self {
            Self::Found(found) => Ok((found, Vec::new())),
            Self::Hits { found, snippets } => Ok((found, snippets)),
            other => Err(other.mismatch()),
        }
    }

    /// The quotas this answers a [`Request::Quota`] with.
    pub(crate) fn quotas(self) -> Result<Vec<Quota>, Error> {
        match self {
            Self::Quotas(quotas) => Ok(quotas),
            other => Err(other.mismatch()),
        }
    }

    /// The roots this answers a [`Request::QuotaRoots`] with.
    pub(crate) fn quota_roots(self) -> Result<Vec<QuotaRoot>, Error> {
        match self {
            Self::QuotaRoots(roots) => Ok(roots),
            other => Err(other.mismatch()),
        }
    }

    /// The rules this answers a [`Request::Rules`] or [`Request::SetRules`]
    /// with.
    pub(crate) fn rules(self) -> Result<Vec<ServerRule>, Error> {
        match self {
            Self::Rules(rules) => Ok(rules),
            other => Err(other.mismatch()),
        }
    }

    /// The automatic reply this answers a [`Request::Vacation`] or
    /// [`Request::SetVacation`] with.
    pub(crate) fn vacation(self) -> Result<Vacation, Error> {
        match self {
            Self::Vacation(vacation) => Ok(vacation),
            other => Err(other.mismatch()),
        }
    }

    /// The list this answers a [`Request::Acl`] with.
    pub(crate) fn acl(self) -> Result<Vec<AclEntry>, Error> {
        match self {
            Self::Acl(entries) => Ok(entries),
            other => Err(other.mismatch()),
        }
    }

    /// The rights this answers a [`Request::AclRights`] with.
    pub(crate) fn acl_rights(self) -> Result<AclRights, Error> {
        match self {
            Self::AclRights(rights) => Ok(rights),
            other => Err(other.mismatch()),
        }
    }

    /// The server's id this answers a [`Request::CreateIdentity`] with.
    pub(crate) fn created(self) -> Result<String, Error> {
        match self {
            Self::Created(id) => Ok(id),
            other => Err(other.mismatch()),
        }
    }

    /// The principals this answers a [`Request::Principals`] with.
    pub(crate) fn principals(self) -> Result<Vec<SharingPrincipal>, Error> {
        match self {
            Self::Principals(principals) => Ok(principals),
            other => Err(other.mismatch()),
        }
    }

    /// The colors this answers a [`Request::KeywordColors`] with.
    pub(crate) fn keyword_colors(self) -> Result<Vec<KeywordColor>, Error> {
        match self {
            Self::KeywordColors(colors) => Ok(colors),
            other => Err(other.mismatch()),
        }
    }

    /// A driver answered a request with another kind of answer.
    fn mismatch(&self) -> Error {
        Error::Remote(RemoteError::new(
            RemoteErrorKind::Protocol,
            "the account's driver answered with something else than was asked",
        ))
    }
}

/// Identifies the server and mailbox of an approved search. This carries
/// only the same public settings as an account listing, never a password.
#[derive(PartialEq, Eq)]
pub(crate) struct SearchTarget {
    pub(crate) account: AccountId,
    pub(crate) address: EmailAddress,
    pub(crate) settings: ServerSettings,
}

impl std::fmt::Debug for SearchTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchTarget")
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

impl SearchTarget {
    pub(crate) fn current(&self, shared: &Shared, storage: &dyn Storage) -> Result<bool, Error> {
        Ok(!matches!(self.settings, ServerSettings::Pop3(_))
            && storage.account(self.account)?.is_some_and(|account| {
                account.address == self.address && account.settings.as_ref() == Some(&self.settings)
            })
            && shared.permits_checked_search(self.account))
    }
}

/// A [`Request`] and where its answer goes.
#[derive(Debug)]
pub(crate) struct Job {
    pub(crate) request: Request,
    pub(crate) reply: mpsc::Sender<Result<Reply, Error>>,
    pub(crate) abandon: Abandon,
}

/// A caller may stop the whole search. A timeout ends only this account's
/// request, and checked searches also bind it to one approved destination.
#[derive(Debug, Default)]
pub(crate) struct SearchApproval {
    pub(crate) target: Option<Arc<SearchTarget>>,
    pub(crate) abandon: Abandon,
    pub(crate) expired: Abandon,
}

impl SearchApproval {
    pub(crate) fn check_waiting(&self) -> Result<(), Error> {
        if self.abandon.is_abandoned() {
            return Err(Error::SearchStopped);
        }
        if self.expired.is_abandoned() {
            return Err(Error::FetchTimedOut);
        }
        Ok(())
    }

    /// Recheck the active account immediately before submitting terms.
    /// A login, opening a folder or a previous search can take a while.
    pub(crate) fn check(&self, ctx: &Ctx<'_>) -> Result<(), Error> {
        if self.target.is_none() {
            return self.check_waiting();
        }
        self.check_in(ctx, &*ctx.lock()?)
    }

    /// A response can race a switch to another server or delegated mailbox.
    /// Verify its destination under the same lock that will save its hits.
    pub(crate) fn check_in(&self, ctx: &Ctx<'_>, storage: &dyn Storage) -> Result<(), Error> {
        if let Some(target) = &self.target
            && (target.account != ctx.account || !target.current(ctx.shared, storage)?)
        {
            return Err(Error::SearchTargetChanged);
        }
        // Even acquiring the storage lock can outlive the caller.
        self.check_waiting()
    }
}

impl Request {
    pub(crate) fn search_approval(&self) -> Option<&SearchApproval> {
        match self {
            Self::Search { approval, .. } => approval.as_ref(),
            _ => None,
        }
    }

    /// A reused connection may still point to the old server. Conversely,
    /// a deferred request may predate the current connection.
    pub(crate) fn check_target(
        &self,
        ctx: &Ctx<'_>,
        live: Option<&SearchTarget>,
    ) -> Result<(), Error> {
        if let Some(approval) = self.search_approval() {
            if let (Some(live), Some(target)) = (live, approval.target.as_deref())
                && live != target
            {
                return Err(Error::SearchTargetChanged);
            }
            approval.check(ctx)?;
        }
        Ok(())
    }
}

impl Job {
    /// Skip abandoned file reads, uncached requests and expired one-off
    /// searches. Other requests can populate the cache after callers leave.
    pub(crate) fn is_abandoned(&self) -> bool {
        if let Some(approval) = self.request.search_approval() {
            return approval.check_waiting().is_err();
        }
        matches!(
            self.request,
            Request::Part { .. }
                | Request::PartRange { .. }
                | Request::Source { .. }
                | Request::Search { .. }
                | Request::List { .. }
                | Request::Heads { .. }
                | Request::Raw { .. }
        ) && self.abandon.is_abandoned()
    }
}

/// See [`Driver::unsynced`].
pub(crate) struct Unsynced {
    /// The listing of the folders is among it.
    pub listing: bool,
    pub mailboxes: Vec<MailboxId>,
    /// Whether the last round failed at any of this, rather than leave it
    /// untried.
    pub tried: bool,
}

/// Something that answers [`Request`]s over a live connection.
pub(crate) trait Serve {
    /// Answers `request`, keeping and announcing what it downloaded. A
    /// capability the server lacks fails with
    /// [`RemoteErrorKind::Unsupported`](crate::RemoteErrorKind).
    fn serve(&mut self, ctx: &Ctx<'_>, request: &Request) -> Result<Reply, Error>;
}

/// One account's protocol, with its connection. Lives on the account's
/// worker thread. A call that fails with
/// [`RemoteErrorKind::Unreachable`](crate::RemoteErrorKind) leaves the
/// driver unusable: the worker drops it and [`connect`]s again.
pub(crate) trait Driver: Serve + Send {
    /// One sync round (see [`Scope`]): replays the operations queued for the
    /// server ([`crate::ops`]), sends the flags and keywords changed here,
    /// then brings the stored mailboxes and messages in step with the
    /// server, announcing each step. Calls `between` before each step that
    /// talks to the server. A request the server refuses fails only the
    /// step; the round goes on. A driver with
    /// [`take_refusal`](Self::take_refusal) then succeeds and keeps the
    /// first such error there, any other returns it at the round's end.
    fn sync(
        &mut self,
        ctx: &Ctx<'_>,
        scope: &Scope,
        between: &mut Between<'_>,
    ) -> Result<(), Error>;

    /// Downloads the bodies the server's listing gave no preview of, newest
    /// first, so that lists show one for each recent message: those of
    /// stored messages lighter than
    /// [`EngineOptions::prefetch_bytes`](crate::EngineOptions::prefetch_bytes).
    /// Each is kept and announced like a body somebody asked for. Calls
    /// `between` before each download; breaking ends the pass,
    /// successfully. A pass ends when none is left, and the next one takes
    /// up what this one left. A driver whose server gives previews, or that
    /// holds whole messages already, has nothing to do.
    fn prefetch(&mut self, _ctx: &Ctx<'_>, _between: &mut Between<'_>) -> Result<(), Error> {
        Ok(())
    }

    /// How the server can tell the account of news without being asked,
    /// when it can.
    fn listener(&self) -> Option<Listen>;

    /// The least time the server wants between two polls, when it says so
    /// (a POP3 server's `LOGIN-DELAY`). The worker polls no sooner.
    fn min_poll_interval(&self) -> Option<Duration> {
        None
    }

    /// Takes the texts the server said must be shown to the person
    /// (IMAP `[ALERT]`) since the last call, in the order received. The
    /// worker announces them as [`Event::ServerAlert`] after each round
    /// and request.
    fn take_alerts(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// Whether, since the last call, the sync began to go on without
    /// messages the server keeps failing to provide. The worker announces
    /// it as [`Event::MailIncomplete`].
    fn take_incomplete(&mut self) -> bool {
        false
    }

    /// Takes the first request the server refused in the last round, when
    /// the round completed all the same: everything else is in step, so the
    /// worker goes on as after any success and only shows the refusal.
    fn take_refusal(&mut self) -> Option<RemoteError> {
        None
    }

    /// What the rounds could not sync because the server failed at it or put
    /// it off; the worker tries that again before the next regular round.
    fn unsynced(&self) -> Option<Unsynced> {
        None
    }

    /// Ends the connection politely.
    fn hang_up(&mut self);
}

/// The exact configuration that opened the connection stays with it. Reading
/// it back from storage after login would race a concurrent reconfiguration.
pub(crate) struct Connected {
    pub(crate) live: Box<dyn Driver>,
    pub(crate) target: SearchTarget,
}

/// Logs the account of `ctx` in and returns its driver.
pub(crate) fn connect(ctx: &Ctx<'_>) -> Result<Connected, Error> {
    let id = ctx.account;
    let account = ctx.lock()?.account(id)?.ok_or(Error::AccountNotFound(id))?;
    let settings = account.settings.ok_or(Error::AccountNotConfigured(id))?;
    let live = match &settings {
        ServerSettings::Imap(imap) => imap::connect(ctx, imap),
        ServerSettings::Pop3(pop3) => pop3::connect(ctx, pop3),
        ServerSettings::Jmap(jmap) => jmap::connect(ctx, jmap),
        ServerSettings::Graph(graph) => graph::connect(ctx, graph),
        ServerSettings::Gmail(gmail) => gmail::connect(ctx, gmail, account.address.as_str()),
    }?;
    Ok(Connected {
        live,
        target: SearchTarget {
            account: id,
            address: account.address,
            settings,
        },
    })
}

/// Whether the protocol of `settings` can keep contacts next to the mail
/// (see [`address_book`]).
pub(crate) fn keeps_contacts(settings: &ServerSettings) -> bool {
    matches!(
        settings,
        ServerSettings::Jmap(_) | ServerSettings::Gmail(_) | ServerSettings::Graph(_)
    )
}

/// The mail accounts the login of `settings` may open. Asked on a connection
/// of its own: the account's worker has none while the one it opens is gone.
pub(crate) fn session_accounts(
    shared: &Shared,
    account: AccountId,
    settings: &ServerSettings,
) -> Result<Vec<JmapAccount>, Error> {
    let _scope = shared.network.enter(account);
    match settings {
        ServerSettings::Jmap(jmap) => jmap::accounts(shared, account, jmap),
        ServerSettings::Imap(_)
        | ServerSettings::Pop3(_)
        | ServerSettings::Graph(_)
        | ServerSettings::Gmail(_) => Err(Error::Remote(RemoteError::new(
            RemoteErrorKind::Unsupported,
            "this account's server has no session with accounts to choose from",
        ))),
    }
}

/// Signs in to the address book `settings`' server keeps next to the mail.
/// `None` for a protocol that keeps none.
pub(crate) fn address_book(
    shared: &Shared,
    account: AccountId,
    settings: &ServerSettings,
) -> Result<Option<Box<dyn AddressBookSession>>, Error> {
    match settings {
        ServerSettings::Jmap(jmap) => jmap::address_book(shared, account, jmap).map(Some),
        ServerSettings::Gmail(_) => gmail::address_book(shared, account).map(Some),
        ServerSettings::Graph(graph) => graph::address_book(shared, account, graph).map(Some),
        ServerSettings::Imap(_) | ServerSettings::Pop3(_) => Ok(None),
    }
}

/// Whether `settings` and `secret` could work at all: hosts that are one
/// token, real ports, a login name that fits a protocol line, a secret to
/// send. Returns the secret to keep for the account; `None` when its
/// credentials live elsewhere (an OAuth 2.0 grant's do).
pub(crate) fn validate<'a>(
    settings: &'a ServerSettings,
    secret: Option<&'a str>,
) -> Result<Option<&'a str>, Error> {
    match settings {
        ServerSettings::Imap(imap) => imap::validate(imap, secret),
        ServerSettings::Pop3(pop3) => pop3::validate(pop3, secret),
        ServerSettings::Jmap(jmap) => jmap::validate(jmap, secret),
        ServerSettings::Graph(_) => graph::validate(secret),
        ServerSettings::Gmail(gmail) => gmail::validate(gmail, secret),
    }
}

/// Signs in with `settings` once and signs out again: the proof that they
/// work, before anything is kept. `secret` is what the caller supplied with
/// them.
pub(crate) fn verify(
    shared: &Shared,
    account: AccountId,
    settings: &ServerSettings,
    secret: Option<&str>,
) -> Result<(), Error> {
    let _scope = shared.network.enter(account);
    match settings {
        ServerSettings::Imap(imap) => imap::verify(shared, account, imap, secret),
        ServerSettings::Pop3(pop3) => pop3::verify(shared, account, pop3, secret),
        ServerSettings::Jmap(jmap) => jmap::verify(shared, account, jmap, secret),
        ServerSettings::Graph(graph) => graph::verify(shared, account, graph, secret),
        ServerSettings::Gmail(gmail) => {
            let address = shared
                .lock()?
                .account(account)?
                .ok_or(Error::AccountNotFound(account))?
                .address;
            gmail::verify(shared, account, gmail, address.as_str())
        }
    }
}

/// How a change of where a message lives reaches the account's server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Placement {
    /// The server names the new place (IMAP's uid, Graph's message id): the
    /// message is *pending* here until the operation has been replayed.
    Pending,
    /// Ids survive the change (JMAP, Gmail): the message is final here at once,
    /// and the operation is queued all the same.
    Direct,
    /// The change is local only (a POP3 account's folders): nothing is
    /// queued.
    Local,
}

/// How `settings`' account handles moves, copies, deletions and changes of
/// the folder tree.
pub(crate) fn placement(settings: &ServerSettings) -> Placement {
    match settings {
        ServerSettings::Imap(_) | ServerSettings::Graph(_) => Placement::Pending,
        ServerSettings::Jmap(_) | ServerSettings::Gmail(_) => Placement::Direct,
        ServerSettings::Pop3(_) => Placement::Local,
    }
}

/// Whether the engine addresses the parent by its server id (JMAP, Graph,
/// Gmail), rather than building a hierarchical name (IMAP).
pub(crate) fn parent_by_id(settings: &ServerSettings) -> bool {
    matches!(
        settings,
        ServerSettings::Jmap(_) | ServerSettings::Graph(_) | ServerSettings::Gmail(_)
    )
}

/// Whether the account's server keeps its sending identities and is the one
/// to create and delete them (JMAP): an identity made here is made there
/// first, since the server may refuse an address the person cannot send as.
pub(crate) fn identities_on_server(settings: &ServerSettings) -> bool {
    matches!(settings, ServerSettings::Jmap(_))
}

/// The part of `criteria` a [`Request::List`] leaves to `settings`' server.
/// The caller compares the rest with what the server says of each message.
pub(crate) fn listing_criteria(
    settings: &ServerSettings,
    mut criteria: SearchCriteria,
) -> SearchCriteria {
    match settings {
        // The session would read the structure of every message for it.
        ServerSettings::Imap(_) => criteria.has_attachments = None,
        // Graph searches for text apart from every filter, and gives up
        // after a number of hits.
        ServerSettings::Graph(_) => criteria.from = None,
        ServerSettings::Pop3(_) | ServerSettings::Jmap(_) | ServerSettings::Gmail(_) => {}
    }
    criteria
}

/// Whether `settings`' server tells nothing of a message short of handing it
/// out (POP3): the account stores what it reads, so a [`Request::Search`]
/// brings what matches, and there is no [`Request::List`].
pub(crate) fn stores_what_it_lists(settings: &ServerSettings) -> bool {
    matches!(settings, ServerSettings::Pop3(_))
}

/// The name a [`Request::List`] gives the stored `message` of `mailbox`.
pub(crate) fn listed_id(mailbox: &StoredMailbox, message: &MessageRef) -> Option<String> {
    message
        .remote_id
        .clone()
        .or_else(|| Some(imap::listed_id(mailbox.uid_validity?, message.uid)))
}

/// Whether the account's folders are labels on its messages (Gmail): a
/// message sits in every label it has, and deleting a label leaves the
/// messages where they are.
pub(crate) fn folders_are_labels(settings: &ServerSettings) -> bool {
    matches!(settings, ServerSettings::Gmail(_))
}

/// What a request needs of the account's protocol, for those requests whose
/// answer is known from the protocol alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Capability {
    /// Reading the account's storage quotas.
    Quota,
    /// Subscribing to and unsubscribing from folders.
    Subscriptions,
    /// Reading and changing the access control list of a mailbox.
    Acl,
    /// Coloring a folder (IMAP METADATA, Gmail's label colors).
    MailboxColors,
    /// Making a folder with a role (Sent, Archive, …) on the server.
    FolderRoles,
    /// Sorting messages into Outlook's Focused and Other tabs.
    FocusedInbox,
    /// Giving keywords colors (Outlook categories).
    KeywordColors,
}

/// The refusal for a request that `settings`' protocol can never serve, so
/// that no connection is made (or operation queued) only to be refused by
/// the server. `None` when the protocol has the capability, or when the
/// server decides (IMAP and JMAP servers differ).
pub(crate) fn lacks(settings: &ServerSettings, capability: Capability) -> Option<Error> {
    let message = match (settings, capability) {
        (ServerSettings::Pop3(_), Capability::Quota) => "POP3 does not report account quotas",
        (ServerSettings::Graph(_), Capability::Quota) => "Graph has no mail quota to report",
        (ServerSettings::Gmail(_), Capability::Quota) => "Gmail REST does not expose storage quota",
        (ServerSettings::Graph(_), Capability::Subscriptions) => {
            "folder subscriptions are not offered by Graph"
        }
        (ServerSettings::Gmail(_), Capability::Subscriptions) => {
            "Gmail labels do not support folder subscriptions"
        }
        (
            ServerSettings::Pop3(_) | ServerSettings::Graph(_) | ServerSettings::Gmail(_),
            Capability::Acl,
        ) => "this account's server has no access control lists on its mailboxes",
        (
            ServerSettings::Pop3(_) | ServerSettings::Jmap(_) | ServerSettings::Graph(_),
            Capability::MailboxColors,
        ) => "this account's server has no folder colors",
        (
            ServerSettings::Imap(_) | ServerSettings::Graph(_) | ServerSettings::Gmail(_),
            Capability::FolderRoles,
        ) => "this account's server cannot give a new folder a role",
        (
            ServerSettings::Imap(_)
            | ServerSettings::Pop3(_)
            | ServerSettings::Jmap(_)
            | ServerSettings::Gmail(_),
            Capability::FocusedInbox,
        ) => "this account's server has no Focused Inbox",
        (
            ServerSettings::Imap(_)
            | ServerSettings::Pop3(_)
            | ServerSettings::Jmap(_)
            | ServerSettings::Gmail(_),
            Capability::KeywordColors,
        ) => "this account's server has no keyword colors",
        _ => return None,
    };
    Some(Error::Remote(RemoteError::new(
        RemoteErrorKind::Unsupported,
        message,
    )))
}

/// What storage already has of what `request` asks for, so that no server
/// is asked twice for it.
pub(crate) fn stored_reply(
    storage: &dyn Storage,
    request: &Request,
) -> Result<Option<Reply>, Error> {
    match request {
        Request::Body { id, .. } => Ok(storage
            .message_body(*id)?
            .map(|raw| Reply::Body(Box::new(parse::body(*id, &raw))))),
        Request::Source { id, .. } => Ok(storage.message_body(*id)?.map(Reply::Source)),
        Request::Part { id, part, .. } => {
            if let Some(cached) = storage.message_part(*id, part)? {
                return Ok(Some(Reply::Part(cached)));
            }
            Ok(storage
                .message_body(*id)?
                .and_then(|raw| parse::part(&raw, part))
                .map(Reply::Part))
        }
        Request::PartRange {
            id,
            part,
            offset,
            length,
            ..
        } => {
            let whole = match storage.message_part(*id, part)? {
                Some(cached) => Some(cached),
                None => storage
                    .message_body(*id)?
                    .and_then(|raw| parse::part(&raw, part)),
            };
            Ok(whole.map(|whole| Reply::Range(cut(whole, *offset, *length))))
        }
        Request::Structures { .. }
        | Request::Older { .. }
        | Request::Archive { .. }
        | Request::OpenArchived { .. }
        | Request::List { .. }
        | Request::Heads { .. }
        | Request::Raw { .. }
        | Request::Search { .. }
        | Request::Quota
        | Request::QuotaRoots
        | Request::Rules
        | Request::SetRules(_)
        | Request::Vacation
        | Request::SetVacation(_)
        | Request::Thread { .. }
        | Request::Acl { .. }
        | Request::AclRights { .. }
        | Request::SetAcl { .. }
        | Request::DeleteAcl { .. }
        | Request::SetQuota { .. }
        | Request::UpdateIdentity(_)
        | Request::CreateIdentity(_)
        | Request::DestroyIdentity { .. }
        | Request::Principals
        | Request::SetFocused { .. }
        | Request::KeywordColors
        | Request::SetKeywordColor { .. } => Ok(None),
    }
}

/// Reads the text of up to `limit` stored bodies whose text was never kept
/// (stored before text was indexed, or unreadable then) and keeps it, so
/// search finds them. Returns whether more wait. Needs no server.
pub(crate) fn index_stored(ctx: &Ctx<'_>, limit: u32) -> Result<bool, Error> {
    let mut storage = ctx.lock()?;
    let ids = storage.unindexed_bodies(limit)?;
    let mut updated = Vec::new();
    for &id in &ids {
        let Some(raw) = storage.message_body(id)? else {
            continue;
        };
        let text = text_of(&parse::body(id, &raw));
        if let Some(summary) = storage.set_message_text(id, &text)? {
            updated.push(summary);
        }
    }
    if !updated.is_empty() {
        storage.publish(Event::MessagesUpserted(updated));
    }
    Ok(u32::try_from(ids.len()).is_ok_and(|read| read >= limit))
}

/// Keeps a message's raw bytes with their text and lists their files, under
/// one lock: files listed from the structure must never be served from bytes
/// that hold others. `None` when the message is gone.
pub(crate) fn keep_body(
    storage: &mut Locked<'_>,
    id: MessageId,
    raw: Vec<u8>,
    text: &MessageText,
    listing: AttachmentListing,
) -> Result<Option<MessageSummary>, Error> {
    if storage
        .set_message_body(id, raw, text.preview.clone())?
        .is_none()
    {
        return Ok(None);
    }
    storage.index_attachments(id, None, listing)?;
    Ok(storage.set_message_text(id, text)?)
}

/// What storage keeps of `body` for search and lists: its text (the plain
/// text, else what the HTML reads as), a preview, whether it has files and
/// what they are called.
pub(crate) fn text_of(body: &MessageBody) -> MessageText {
    let text = body.text.clone().unwrap_or_default();
    let mut attachment_names: Vec<String> = Vec::new();
    let mut attachment_types: Vec<String> = Vec::new();
    for file in body.attachments.iter().filter(|file| !file.inline) {
        if let Some(name) = file.name.as_deref().filter(|name| !name.is_empty())
            && !attachment_names.iter().any(|known| known == name)
        {
            attachment_names.push(name.to_owned());
        }
        let media_type = file.mime_type.to_ascii_lowercase();
        if !media_type.is_empty() && !attachment_types.contains(&media_type) {
            attachment_types.push(media_type);
        }
    }
    MessageText {
        preview: parse::preview(&text),
        text,
        has_attachments: parse::has_files(&body.attachments),
        attachment_names,
        attachment_types,
    }
}

/// The ids of those among `summaries` that are not read yet: the ones that
/// are news when they arrive in an inbox.
pub(crate) fn unread<'a>(
    summaries: impl IntoIterator<Item = &'a MessageSummary>,
) -> Vec<MessageId> {
    summaries
        .into_iter()
        .filter(|summary| !summary.flags.seen)
        .map(|summary| summary.id)
        .collect()
}
