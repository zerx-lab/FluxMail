//! What the engine needs from an object-store mail server (JMAP, Microsoft
//! Graph, Gmail): folders and messages addressed by opaque string ids,
//! changes tracked by a server state string rather than IMAP's UIDs.

use std::sync::Arc;
use std::time::Duration;

use fluxmail_proto::{
    AclEntry, AclRights, Correspondent, IdentityFields, JmapAccount, MailboxRole, MessageBody,
    MessageFlags, MessageId, Quota, Rule, SearchCriteria, SharingPrincipal, Vacation,
};

use crate::{
    AddressBookSession, Envelope, FlagEdits, FutureRelease, IdleOutcome, Interrupt, Login,
    RemoteError, SieveSession,
};

/// A filter rule as the server keeps it: folders by the server's id.
pub type ServerRule = Rule<String>;

/// Opens sessions to an object-store mail server (JMAP, Microsoft Graph, Gmail).
pub trait StoreConnector: Send + Sync {
    /// Connects and signs in. `endpoint`: the JMAP session URL; ignored by
    /// Graph and Gmail. `login.username`: Graph's mailbox to open (a shared
    /// one; empty for the signed-in person's own), Gmail's address.
    /// Blocks for at most the implementation's own timeouts.
    fn connect(
        &self,
        endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError>;

    /// Like [`connect`](Self::connect), for an account whose server pushes
    /// news through a Cloud Pub/Sub subscription of the account's own: the
    /// session's [`StoreFeatures::push`] is set, and [`StoreSession::wait`]
    /// pulls the subscription. A server with no such push refuses it.
    fn connect_pubsub(
        &self,
        _endpoint: &str,
        _login: &Login<'_>,
        _pubsub: &PubSub<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        Err(unsupported(
            "the server does not push through Cloud Pub/Sub",
        ))
    }

    /// Like [`connect`](Self::connect), for the JMAP account `account` of
    /// the server's session resource: a shared or delegated account, or a
    /// personal one that is not the primary. `None` is `connect`. A server
    /// with no accounts to choose from refuses a named one.
    fn connect_account(
        &self,
        endpoint: &str,
        login: &Login<'_>,
        account: Option<&str>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        match account {
            None => self.connect(endpoint, login),
            Some(_) => Err(unsupported("the server has no accounts to choose from")),
        }
    }

    /// The mail accounts [`connect_account`](Self::connect_account) can open
    /// for the signed-in person. None is opened: the list also answers when
    /// the one in use is gone
    /// ([`RemoteErrorKind::MailboxUnavailable`](crate::RemoteErrorKind)).
    fn accounts(
        &self,
        _endpoint: &str,
        _login: &Login<'_>,
    ) -> Result<Vec<JmapAccount>, RemoteError> {
        Err(unsupported("the server has no accounts to choose from"))
    }

    /// Opens the account's server-side address book, for a server that
    /// keeps contacts next to the mail (JMAP Contacts, Google People,
    /// Graph). `endpoint` and `login` are as for [`connect`](Self::connect).
    /// A server that has no contacts refuses it as unsupported, or, when it
    /// can only tell after signing in, opens a session with no address book.
    fn address_book(
        &self,
        _endpoint: &str,
        _login: &Login<'_>,
    ) -> Result<Box<dyn AddressBookSession>, RemoteError> {
        Err(unsupported("the server has no address book"))
    }
}

/// The Cloud Pub/Sub topic a server publishes its news to and the pull
/// subscription on it, as their full names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PubSub<'a> {
    /// `projects/{project}/topics/{topic}`.
    pub topic: &'a str,
    /// `projects/{project}/subscriptions/{subscription}`.
    pub subscription: &'a str,
}

/// What a [`StoreSession`]'s server offers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreFeatures {
    /// [`StoreSession::wait`] works.
    pub push: bool,
    /// Folders can be subscribed and unsubscribed.
    pub subscriptions: bool,
    /// [`StoreSession::quota`] works.
    pub quota: bool,
    /// The largest message the server accepts, in bytes, when it says.
    pub max_upload: Option<u64>,
    /// [`StoreSession::send_receipt`] works: the server sends read receipts
    /// (MDN) itself.
    pub receipts: bool,
    /// [`StoreSession::rules`] and [`StoreSession::set_rules`] work: the
    /// server runs the account's filter rules.
    pub rules: bool,
    /// [`StoreSession::vacation`] and [`StoreSession::set_vacation`] work.
    pub vacation: bool,
    /// [`Envelope::hold_until`] works with [`StoreSession::submit`]: the
    /// server holds the message until then, with no way to take it back.
    pub deferred_send: bool,
    /// How far ahead, and until when, the server holds a message with
    /// [`deferred_send`](Self::deferred_send); `None`: it states no limit.
    pub hold_limit: Option<FutureRelease>,
    /// [`StoreSession::fetch_part_range`] cuts a range of a part on the
    /// server, so that the rest of the part is not downloaded.
    pub part_ranges: bool,
    /// The server shares mailboxes with other people (JMAP principals,
    /// RFC 9670): [`StoreSession::principals`] and the mailbox list calls
    /// work.
    pub sharing: bool,
}

/// A folder as the server lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFolder {
    /// The server's id for it, sent back to the server as is.
    pub id: String,
    /// The id of the folder holding it; `None` at the top.
    pub parent: Option<String>,
    /// Its own name, not its path.
    pub name: String,
    /// From the server's role or well-known folder; `None` leaves the engine
    /// to recognize it by name.
    pub role: Option<MailboxRole>,
    /// Messages in it.
    pub total: u32,
    /// Messages in it without the seen flag.
    pub unread: u32,
    pub subscribed: bool,
    pub color: Option<fluxmail_proto::MailboxColor>,
    /// The folder belongs to another user and is shared with the account.
    pub shared: bool,
    /// What the account may do in it, when the server says; `None` leaves
    /// the server to refuse what is not allowed.
    pub rights: Option<fluxmail_proto::MailboxRights>,
}

/// An identity configured on the mail server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerIdentity {
    pub remote_id: String,
    pub name: String,
    pub address: fluxmail_proto::EmailAddress,
    pub reply_to: Option<fluxmail_proto::EmailAddress>,
    /// The signature as text, for plain-text bodies.
    pub signature: String,
    /// The signature as the server keeps it in HTML; `None` when it has none.
    pub signature_html: Option<String>,
    pub is_default: bool,
}

/// A message as listed, parsed by the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteItem {
    /// The server's id for it, sent back to the server as is.
    pub id: String,
    /// The ids of the folders holding it (JMAP or Gmail: several).
    pub folders: Vec<String>,
    /// The server's thread or conversation id.
    pub thread: Option<String>,
    /// The `Message-ID` header, without angle brackets.
    pub message_id: Option<String>,
    /// The `In-Reply-To` ids, without angle brackets.
    pub in_reply_to: Vec<String>,
    /// The `References` ids, without angle brackets.
    pub references: Vec<String>,
    /// Decoded; empty when the message has none.
    pub subject: String,
    pub from: Option<Correspondent>,
    pub to: Vec<Correspondent>,
    pub cc: Vec<Correspondent>,
    /// Seconds since the Unix epoch, UTC: the `Date` header, else the time
    /// the server received the message.
    pub date: i64,
    /// When the server received the message, in the same form: what it orders
    /// and filters by. `None` when it did not say.
    pub received: Option<i64>,
    /// Its size on the server, in bytes.
    pub size: u32,
    pub flags: MessageFlags,
    /// The other keywords, as the server names them.
    pub keywords: Vec<String>,
    /// `None` when the listing does not give attachment information.
    pub has_attachments: Option<bool>,
    /// The start of the text, when the server provides one.
    pub preview: Option<String>,
    /// Outlook's Focused Inbox: `Some(true)` for Focused, `Some(false)` for
    /// Other; `None` when the server has no such classification or did not
    /// say (a stored classification then stays).
    pub focused: Option<bool>,
    /// How urgent the server calls the message (Graph's `importance`);
    /// `None` is normal, or the server did not say.
    pub priority: Option<fluxmail_proto::Priority>,
    /// From the listing headers; never proof that one-click is authorized.
    pub unsubscribe_hint: Option<fluxmail_proto::UnsubscribeHint>,
    /// The `List-Id` header, without angle brackets.
    pub list_id: Option<String>,
    /// The follow-up flag's due and completion dates, when the server keeps
    /// them (Graph's `flag`). `None` when it has none.
    pub follow_up: Option<fluxmail_proto::FollowUp>,
}

/// A change to the flags and keywords of one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEdit {
    pub id: String,
    /// The new values of the flags in `edits`; the others say nothing.
    pub flags: MessageFlags,
    /// Which flags and keywords change.
    pub edits: FlagEdits,
}

/// What the server says of a message of a folder asked for by id: `None` when
/// it is not there.
pub type Lookup = Result<Option<RemoteItem>, RemoteError>;

/// What changed in a folder since a state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Delta {
    /// New or changed in the folder.
    pub upserted: Vec<RemoteItem>,
    /// The ids in `upserted` of the messages that came to the folder since
    /// the state, whether the engine holds them by now or not. Any other one
    /// that is not stored yet is older mail that changed, and no news.
    /// Without meaning when there was no state, or with `reset`.
    pub arrived: Vec<String>,
    /// Ids gone from the folder.
    pub removed: Vec<String>,
    /// The ids in `upserted` of the messages the server did not give in full:
    /// whether they were answered or forwarded is not known, and what is
    /// stored of that stays.
    pub bare: Vec<String>,
    /// The ids of messages that changed, or came, and could not be read for
    /// now. The state has moved past them, so the engine asks for the stored
    /// ones by id until the server answers.
    pub recheck: Vec<String>,
    /// Pass back next time.
    pub state: String,
    /// More changes wait: call again with `state`.
    pub more: bool,
    /// The given state is unknown: drop the stored items of the folder;
    /// `upserted` is the newest `limit` of it.
    pub reset: bool,
}

/// One page of older messages.
#[derive(Debug)]
pub struct BackfillPage {
    pub items: Vec<RemoteItem>,
    /// Replacement mailbox checkpoint for cursor-based backfill.
    pub state: Option<String>,
}

/// Delivery state reported by the submission server for an accepted message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionStatus {
    Pending,
    Final,
    /// The server confirmed that the message was taken back.
    Canceled,
    /// The server has no record of the submission. It says nothing about
    /// whether the message went out: a server may forget one it has sent.
    Unknown,
}

/// What a server search found: the items, and the excerpts the server marked
/// for some of them.
#[derive(Debug, Default)]
pub struct SearchHits {
    /// Newest first.
    pub items: Vec<RemoteItem>,
    /// `(item id, excerpt)`: the excerpt is HTML-ready, with every `&`, `<`
    /// and `>` of the original escaped and each run that matched wrapped in
    /// `<mark>` and `</mark>` (see [`fluxmail_proto::SearchSnippet`]).
    pub snippets: Vec<(String, String)>,
}

/// A read receipt (RFC 8098) for the server to build and send, as JMAP's
/// `MDN/send` (RFC 9007) does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteReceipt<'a> {
    /// The server's id of the message that asked for the receipt.
    pub message: &'a str,
    /// The address the receipt is sent as, bare.
    pub from: &'a str,
    /// The subject of the receipt.
    pub subject: &'a str,
    /// The human-readable part of the receipt.
    pub text: &'a str,
    /// The name the receipt gives for the program that sent it.
    pub reporting_ua: Option<&'a str>,
}

/// What [`StoreSession::archive_page`] found.
#[derive(Debug, Default)]
pub struct ArchivePage {
    /// `None` for a message the server lists and cannot give.
    pub messages: Vec<Option<crate::ArchivedFiles>>,
    /// Whether there are older ones.
    pub more: bool,
    /// When the oldest of them was received, and how many of them in that
    /// second; `None` when the server did not say. The date of a message is
    /// no substitute: it can be any time before or after.
    pub oldest: Option<(i64, u32)>,
}

impl ArchivePage {
    /// [`oldest`](Self::oldest) of messages received at `times`.
    pub fn oldest_of(times: impl IntoIterator<Item = i64>) -> Option<(i64, u32)> {
        times.into_iter().fold(None, |oldest, time| match oldest {
            Some((least, count)) if least < time => Some((least, count)),
            Some((least, count)) if least == time => Some((least, count.saturating_add(1))),
            _ => Some((time, 1)),
        })
    }
}

/// One signed-in connection to an object-store mail server. Calls block on
/// the network; a call that fails with
/// [`RemoteErrorKind::Unreachable`](crate::RemoteErrorKind::Unreachable)
/// leaves the session unusable.
pub trait StoreSession: Send {
    /// What the server offers.
    fn features(&self) -> StoreFeatures;

    /// The server's id of the mail account this session has open, where a
    /// login can open several.
    fn opened_account(&self) -> Option<&str> {
        None
    }

    /// Takes the texts the server said must be shown to the person since
    /// the last call, in order.
    fn take_alerts(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// Whether, since the last call, the sync began to go on without
    /// messages the server keeps failing to provide.
    fn take_incomplete(&mut self) -> bool {
        false
    }

    /// Opens the scope in which reads can be shared across a sync round's
    /// folders. Foreground requests may run on this session during the round.
    fn begin_sync_round(&mut self) {}

    /// Releases the state kept for the current round, including on failure.
    fn end_sync_round(&mut self) {}

    /// Every folder of the account.
    fn folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError>;

    /// What changed in `folder` since `state`. With `state: None`: the newest
    /// `limit` items of the folder plus a state.
    fn changes(
        &mut self,
        folder: &str,
        state: Option<&str>,
        limit: u32,
    ) -> Result<Delta, RemoteError>;

    /// Takes the failure following a partially successful `changes` or `older`
    /// page. The engine commits its items and resumable checkpoint before
    /// surfacing the failure. An entirely failed page returns `Err` directly.
    fn take_sync_error(&mut self) -> Option<RemoteError> {
        None
    }

    /// `Some` means backfill uses the mailbox checkpoint. The value says
    /// whether that checkpoint has more results. `None` uses a message ID.
    fn checkpoint_has_older(&self, _state: Option<&str>) -> Option<bool> {
        None
    }

    /// Whether `changes` from the checkpoint `state` on tells what happens
    /// to every message of the folder. When not, the engine asks for the
    /// messages it has from elsewhere, as from a search, by id.
    fn reports_whole_folder(&self, _state: &str) -> bool {
        true
    }

    /// Up to `count` older items, newest first. `boundary` is either a
    /// checkpoint with more results or the oldest stored item's ID.
    fn older(
        &mut self,
        folder: &str,
        boundary: &str,
        count: u32,
    ) -> Result<BackfillPage, RemoteError>;

    /// Each of the messages `ids` as `folder` lists it now, in their order;
    /// `None` for one that is not there. A failure that concerns one message
    /// is its answer; one that would meet the others as well fails the call.
    /// A session that cannot look messages up refuses with
    /// [`RemoteErrorKind::Unsupported`](crate::RemoteErrorKind), and the
    /// engine lists the whole folder anew instead.
    fn items(&mut self, _folder: &str, _ids: &[&str]) -> Result<Vec<Lookup>, RemoteError> {
        Err(unsupported("the server cannot list single messages"))
    }

    /// How many messages of `folder` the server says hold files; `None` when
    /// it does not tell.
    fn archive_total(&mut self, _folder: &str) -> Result<Option<u32>, RemoteError> {
        Ok(None)
    }

    /// Up to `count` messages of `folder` that hold files, newest first:
    /// those received at `until` (Unix seconds) or before, without the first
    /// `skip`. No content is downloaded.
    fn archive_page(
        &mut self,
        _folder: &str,
        _until: Option<i64>,
        _skip: u32,
        _count: u32,
    ) -> Result<ArchivePage, RemoteError> {
        Err(unsupported("the server cannot list old files"))
    }

    /// The id of a message of `folder` whose `Message-ID` header is
    /// `message_id` (without angle brackets), stored there by
    /// [`append`](Self::append) with the date `received`; `None` when there
    /// is none.
    fn find_message(
        &mut self,
        folder: &str,
        message_id: &str,
        received: i64,
    ) -> Result<Option<String>, RemoteError> {
        let criteria = SearchCriteria {
            since: Some(received),
            before: Some(received.saturating_add(1)),
            ..SearchCriteria::default()
        };
        let found = self.search(Some(folder), &criteria, u32::MAX)?;
        Ok(found
            .into_iter()
            .find(|item| item.message_id.as_deref() == Some(message_id))
            .map(|item| item.id))
    }

    /// Every message of the conversation the server calls `id` (a message's
    /// [`RemoteItem::thread`]), with the folders each is in. A server that
    /// cannot list a conversation refuses with
    /// [`RemoteErrorKind::Unsupported`](crate::RemoteErrorKind).
    fn thread(&mut self, _id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
        Err(RemoteError::new(
            crate::RemoteErrorKind::Unsupported,
            "the server cannot list a conversation",
        ))
    }

    /// The raw RFC 5322 bytes of a message; `None` when it is gone.
    fn fetch_raw(&mut self, id: &str) -> Result<Option<Vec<u8>>, RemoteError>;

    /// A message's structured body without downloading its attachments, when
    /// the server offers one; `None` lets the driver fall back to
    /// [`fetch_raw`](Self::fetch_raw).
    fn fetch_body(
        &mut self,
        _id: &str,
        _message: MessageId,
    ) -> Result<Option<MessageBody>, RemoteError> {
        Ok(None)
    }

    /// Decodes an attachment by its server-issued identifier, such as a JMAP
    /// blob id, Graph attachment id or Gmail attachment id. `None` when the
    /// message or part is gone.
    fn fetch_part(&mut self, id: &str, part: &str) -> Result<Option<Vec<u8>>, RemoteError>;

    /// The decoded bytes of a part from `offset`, at most `length` of them;
    /// `None` when the message or part is gone. Only for a session whose
    /// [`StoreFeatures::part_ranges`] is set.
    fn fetch_part_range(
        &mut self,
        _id: &str,
        _part: &str,
        _offset: u64,
        _length: u64,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        Err(unsupported("the server cannot cut a range of a part"))
    }

    /// Makes each message's edits on the server. Flags and keywords that
    /// are not edited stay as the server has them: another client may have
    /// changed them since they were last read.
    fn set_flags(&mut self, changes: &[RemoteEdit]) -> Result<(), RemoteError>;

    /// Moves messages from folder `from` to folder `to`. Returns (old id,
    /// new id) per moved item; equal ids where the server keeps them.
    fn move_items(
        &mut self,
        ids: &[String],
        from: &str,
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError>;

    /// Copies messages into folder `to`. Returns (old id, new id) per copy.
    fn copy_items(
        &mut self,
        ids: &[String],
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError>;

    /// Deletes messages from `folder` for good. Where a message is one
    /// object in any number of folders, the server is asked where each is
    /// now: one that another folder shows as well only leaves `folder`, and
    /// one that is no longer in `folder` is left alone. Returns the ids of
    /// both; the others are gone. A message that cannot leave `folder` is
    /// refused once the rest is done.
    fn destroy(&mut self, ids: &[String], folder: &str) -> Result<Vec<String>, RemoteError>;

    /// The ids of the unread messages of `folder` that the server received
    /// before `before` (Unix seconds), without their content: the cheapest
    /// listing the server has, paged as its limits ask.
    fn unread_ids(&mut self, folder: &str, before: i64) -> Result<Vec<String>, RemoteError>;

    /// The ids of the messages of `folder` that match `criteria` as far as
    /// the server can judge them, with the token of the page after these, if
    /// any; `page` is the token of the page to list, `None` for the first.
    /// The server's dates are those it received the messages at.
    fn list_ids(
        &mut self,
        folder: &str,
        criteria: &SearchCriteria,
        _page: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), RemoteError> {
        let found = self.search(Some(folder), criteria, u32::MAX)?;
        Ok((found.into_iter().map(|item| item.id).collect(), None))
    }

    /// Marks these messages read, as few requests as the server's limits
    /// allow. A message that is gone is skipped; any other refusal fails the
    /// call after the rest has been sent.
    fn mark_read(&mut self, ids: &[String]) -> Result<(), RemoteError>;

    /// Creates a folder under `parent` (`None`: at the top); returns its id.
    /// With a `role` the server is asked to make it that special folder
    /// (Sent, Archive, …); a server that cannot refuses with
    /// [`RemoteErrorKind::Unsupported`](crate::RemoteErrorKind).
    fn create_folder(
        &mut self,
        parent: Option<&str>,
        name: &str,
        role: Option<MailboxRole>,
    ) -> Result<String, RemoteError>;

    /// Renames a folder or moves it under another parent.
    fn rename_folder(
        &mut self,
        id: &str,
        parent: Option<&str>,
        name: &str,
    ) -> Result<(), RemoteError>;

    /// Deletes a folder with its messages.
    fn delete_folder(&mut self, id: &str) -> Result<(), RemoteError>;

    /// Subscribes to a folder or drops the subscription; a server without
    /// subscriptions ([`StoreFeatures::subscriptions`]) refuses it.
    fn set_subscribed(&mut self, id: &str, subscribed: bool) -> Result<(), RemoteError>;

    /// Stores a message in a folder; returns its id. `received` is the
    /// time (Unix seconds) the server should keep as the message's received
    /// date, where it can; `None` is now.
    fn append(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
    ) -> Result<String, RemoteError>;

    /// [`append`](Self::append) for an import, which is gone on with when it
    /// is interrupted. A session that stores a message in several steps tells
    /// `created` its id as soon as the server gives it; what is there by then
    /// is for [`finish_import`](Self::finish_import) to complete. Comes right
    /// after a [`find_message`](Self::find_message) that found nothing when
    /// an earlier upload ended without an id.
    fn import(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: i64,
        _created: &mut dyn FnMut(&str),
    ) -> Result<String, RemoteError> {
        self.append(folder, raw, flags, Some(received))
    }

    /// Completes the message `id` of an [`import`](Self::import) that was
    /// interrupted, with the same arguments; `false` when `folder` does not
    /// hold it any more.
    fn finish_import(
        &mut self,
        _folder: &str,
        _id: &str,
        _raw: &[u8],
        _flags: MessageFlags,
        _received: i64,
    ) -> Result<bool, RemoteError> {
        Ok(false)
    }

    /// Stores a replacement for `replaces`, with `received` as in
    /// [`append`](Self::append). The boolean is true if the server already
    /// removed the old message.
    fn append_replacing(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
        _replaces: &str,
    ) -> Result<(String, bool), RemoteError> {
        self.append(folder, raw, flags, received)
            .map(|id| (id, false))
    }

    /// Sends `raw` to `envelope`; the server keeps the sent copy (JMAP: in
    /// `sent_folder`). When submission uses recipient headers rather than a
    /// separate envelope (Gmail), restore the blind recipients from `envelope`.
    /// An envelope with [`Envelope::hold_until`] is only passed when
    /// [`StoreFeatures::deferred_send`] is set.
    fn submit(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        sent_folder: Option<&str>,
    ) -> Result<(), RemoteError>;

    /// Sends `raw` to `envelope` and keeps no copy. A server that sends only
    /// what it stores (JMAP) may keep the message in `_staging` until it is
    /// sent.
    fn submit_unfiled(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        _staging: &str,
    ) -> Result<(), RemoteError> {
        self.submit(raw, envelope, None)
    }

    /// Submits a replacement for `replaces`. Returns true if the server
    /// already removed the old message.
    fn submit_replacing(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        sent_folder: Option<&str>,
        _replaces: &str,
    ) -> Result<bool, RemoteError> {
        self.submit(raw, envelope, sent_folder).map(|()| false)
    }

    /// Identities available for submission on this server.
    fn server_identities(&mut self) -> Result<Vec<ServerIdentity>, RemoteError> {
        Err(RemoteError::new(
            crate::RemoteErrorKind::Unsupported,
            "the server does not expose sending identities",
        ))
    }

    /// Writes the name, reply-to address and signature of `identity` to the
    /// server identity it is bound to ([`Identity::remote_id`](fluxmail_proto::Identity)),
    /// so that the next sync of the server's identities keeps the edit. A
    /// server that cannot change them refuses with
    /// [`RemoteErrorKind::Unsupported`](crate::RemoteErrorKind).
    fn update_identity(&mut self, _identity: &fluxmail_proto::Identity) -> Result<(), RemoteError> {
        Err(RemoteError::new(
            crate::RemoteErrorKind::Unsupported,
            "the server does not change sending identities",
        ))
    }

    /// Makes the sending identity `identity` describes on the server (its
    /// address, name, reply-to address and signatures); returns the id the
    /// server gave it. A server that refuses the address (JMAP's
    /// `forbiddenFrom`) or cannot make identities fails the call.
    fn create_identity(&mut self, _identity: &IdentityFields) -> Result<String, RemoteError> {
        Err(RemoteError::new(
            crate::RemoteErrorKind::Unsupported,
            "the server does not create sending identities",
        ))
    }

    /// Deletes the sending identity the server knows as `remote_id`. A
    /// server that keeps the identity (JMAP's `forbidden`) fails the call.
    fn destroy_identity(&mut self, _remote_id: &str) -> Result<(), RemoteError> {
        Err(RemoteError::new(
            crate::RemoteErrorKind::Unsupported,
            "the server does not delete sending identities",
        ))
    }

    /// The account's filter rules as the server runs them, in order;
    /// refused unless [`StoreFeatures::rules`].
    fn rules(&mut self) -> Result<Vec<ServerRule>, RemoteError> {
        Err(no_rules())
    }

    /// Replaces the account's filter rules with `rules`, in order: a rule
    /// with an id the server knows is updated, one without is created, and
    /// the server's rules missing from `rules` are deleted. Returns the
    /// rules as stored, with their ids. A rule the server cannot express is
    /// refused with [`RemoteErrorKind::Unsupported`](crate::RemoteErrorKind)
    /// before anything changes.
    fn set_rules(&mut self, _rules: &[ServerRule]) -> Result<Vec<ServerRule>, RemoteError> {
        Err(no_rules())
    }

    /// The account's automatic reply; refused unless
    /// [`StoreFeatures::vacation`].
    fn vacation(&mut self) -> Result<Vacation, RemoteError> {
        Err(no_vacation())
    }

    /// Sets the account's automatic reply. A setting the server cannot
    /// express (an HTML reply, a start date) is refused with
    /// [`RemoteErrorKind::Unsupported`](crate::RemoteErrorKind).
    fn set_vacation(&mut self, _vacation: &Vacation) -> Result<(), RemoteError> {
        Err(no_vacation())
    }

    /// The account's Sieve scripts as a ManageSieve-shaped session that
    /// takes this connection over (JMAP, RFC 9661); refused with
    /// [`RemoteErrorKind::Unsupported`](crate::RemoteErrorKind) where the
    /// server keeps no scripts for the account.
    fn sieve(self: Box<Self>) -> Result<Box<dyn SieveSession>, RemoteError> {
        Err(unsupported(
            "the server keeps no Sieve scripts for the account",
        ))
    }

    /// Moves messages to the Focused tab (`true`) or the Other tab of
    /// Outlook's Focused Inbox; a server without it refuses with
    /// [`RemoteErrorKind::Unsupported`](crate::RemoteErrorKind).
    fn set_focused(&mut self, _ids: &[String], _focused: bool) -> Result<(), RemoteError> {
        Err(unsupported("the server has no Focused Inbox"))
    }

    /// The colors the server gives its keywords; a server without them
    /// refuses with [`RemoteErrorKind::Unsupported`](crate::RemoteErrorKind).
    fn keyword_colors(&mut self) -> Result<Vec<fluxmail_proto::KeywordColor>, RemoteError> {
        Err(unsupported("the server has no keyword colors"))
    }

    /// Gives `keyword` a color, making the keyword when the server does not
    /// list it.
    fn set_keyword_color(
        &mut self,
        _keyword: &str,
        _color: fluxmail_proto::KeywordHue,
    ) -> Result<(), RemoteError> {
        Err(unsupported("the server has no keyword colors"))
    }

    /// Sets a mailbox color and returns the value accepted by the server.
    fn set_mailbox_color(
        &mut self,
        _id: &str,
        _color: Option<&fluxmail_proto::MailboxColor>,
    ) -> Result<Option<fluxmail_proto::MailboxColor>, crate::Error> {
        Err(RemoteError::new(
            crate::RemoteErrorKind::Unsupported,
            "the server does not support mailbox colors",
        )
        .into())
    }

    /// The principals mailboxes can be shared with; refused unless
    /// [`StoreFeatures::sharing`].
    fn principals(&mut self) -> Result<Vec<SharingPrincipal>, RemoteError> {
        Err(no_sharing())
    }

    /// Who the folder `folder` is shared with and how: an entry per
    /// principal id, its rights as RFC 4314 letters; refused unless
    /// [`StoreFeatures::sharing`].
    fn folder_acl(&mut self, _folder: &str) -> Result<Vec<AclEntry>, RemoteError> {
        Err(no_sharing())
    }

    /// What the server lets `identifier` (a principal id) have in `folder`:
    /// the groups of rights that can be given or taken away together.
    fn folder_acl_rights(
        &mut self,
        _folder: &str,
        _identifier: &str,
    ) -> Result<AclRights, RemoteError> {
        Err(no_sharing())
    }

    /// Changes the rights of `identifier` in `folder`: `rights` replaces
    /// them, or with a leading `+` or `-` adds or takes away just those.
    fn set_folder_acl(
        &mut self,
        _folder: &str,
        _identifier: &str,
        _rights: &str,
    ) -> Result<(), RemoteError> {
        Err(no_sharing())
    }

    /// Stops sharing `folder` with `identifier`.
    fn delete_folder_acl(&mut self, _folder: &str, _identifier: &str) -> Result<(), RemoteError> {
        Err(no_sharing())
    }

    /// Maximum delay in seconds for a server-held, cancelable submission.
    fn max_delayed_send(&self) -> u32 {
        0
    }

    /// Holds a message on the server and returns its submission id and undo status.
    fn submit_delayed(
        &mut self,
        _raw: &[u8],
        _envelope: &Envelope,
        _sent_folder: Option<&str>,
        _seconds: u32,
    ) -> Result<(String, SubmissionStatus), RemoteError> {
        Err(unsupported_undo())
    }

    /// The ids of every submission of a message with this `Message-ID`
    /// (without angle brackets), as
    /// [`submission_status`](Self::submission_status) takes them: what
    /// became of a message handed over to be held whose answer was lost.
    ///
    /// None means only that no record was found, as
    /// [`Unknown`](SubmissionStatus::Unknown) does: never that the message
    /// was not sent, so it may not be sent again unasked. An id may be
    /// derived from the `Message-ID` alone; its status tells whether there
    /// is a record. A search that fails is an error, and
    /// [`Unsupported`](RemoteErrorKind::Unsupported) one the server can
    /// never do.
    fn find_submissions(&mut self, _message_id: &str) -> Result<Vec<String>, RemoteError> {
        Ok(Vec::new())
    }

    /// Reads the authoritative state after a hold or an uncertain cancellation.
    /// A submission the server cannot find is
    /// [`Unknown`](SubmissionStatus::Unknown), never canceled.
    fn submission_status(&mut self, _id: &str) -> Result<SubmissionStatus, RemoteError> {
        Err(unsupported_undo())
    }

    /// Returns success only after the server confirms cancellation.
    fn cancel_submission(&mut self, _id: &str) -> Result<(), RemoteError> {
        Err(unsupported_undo())
    }

    /// The newest `limit` items matching `criteria`, in `folder` or in the
    /// whole account when `None`.
    fn search(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError>;

    /// Like [`search`](Self::search), with the excerpts the server marked
    /// for the items it found. A server that cannot mark any leaves them
    /// out.
    fn search_hits(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<SearchHits, RemoteError> {
        self.search(folder, criteria, limit)
            .map(|items| SearchHits {
                items,
                snippets: Vec::new(),
            })
    }

    /// Like [Self::search_hits]. Check before following another page or
    /// asking for excerpts. Once the caller stops waiting the engine
    /// discards the answer, including any items from earlier pages.
    fn search_hits_while(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
        waiting: &dyn Fn() -> bool,
    ) -> Result<SearchHits, RemoteError> {
        if !waiting() {
            return Ok(SearchHits::default());
        }
        self.search_hits(folder, criteria, limit)
    }

    /// The account's quotas; refused unless [`StoreFeatures::quota`].
    fn quota(&mut self) -> Result<Vec<Quota>, RemoteError>;

    /// Has the server send a read receipt for a message (JMAP `MDN/send`);
    /// refused unless [`StoreFeatures::receipts`].
    fn send_receipt(&mut self, _receipt: &RemoteReceipt<'_>) -> Result<(), RemoteError> {
        Err(unsupported("the server does not send read receipts"))
    }

    /// Waits for a push (JMAP EventSource) until `timeout`; refused unless
    /// [`StoreFeatures::push`].
    fn wait(&mut self, timeout: Duration) -> Result<IdleOutcome, RemoteError>;

    /// A handle that ends this session from another thread; `None` when the
    /// transport cannot be interrupted.
    fn interrupter(&self) -> Option<Arc<dyn Interrupt>>;

    /// Ends the session politely; errors are of no interest any more.
    fn close(&mut self);
}

fn unsupported_undo() -> RemoteError {
    unsupported("the server does not support cancelable submissions")
}

fn unsupported(message: &str) -> RemoteError {
    RemoteError::new(crate::RemoteErrorKind::Unsupported, message)
}

fn no_rules() -> RemoteError {
    RemoteError::new(
        crate::RemoteErrorKind::Unsupported,
        "the server does not run filter rules",
    )
}

fn no_vacation() -> RemoteError {
    RemoteError::new(
        crate::RemoteErrorKind::Unsupported,
        "the server does not send automatic replies",
    )
}

fn no_sharing() -> RemoteError {
    unsupported("the server does not share mailboxes")
}
