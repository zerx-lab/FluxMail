//! A logged-in IMAP connection as the engine's [`MailSession`].

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{
    AppendMessage, Appended, BodyPart, CatenatePart, CopyUid, FlagState, FlagUpdate, FlagsLeft,
    IdleOutcome, Interrupt, MailSession, MailboxHits, MailboxStatus, MessageUrl, Namespace,
    Namespaces, Notified, PartEncoding, QresyncSelect, QresyncState, RemoteError, RemoteErrorKind,
    RemoteMailbox, RemoteMessage, SelectedMailbox, SessionFeatures, Uid, UrlAccess,
};
use fluxmail_proto::{
    AclEntry, AclRights, MailboxColor, MailboxRights, MailboxRole, MessageFlags, OtherQuota, Quota,
    QuotaLimit, QuotaResource, QuotaRoot, SearchCriteria,
};

use crate::client::{Answer, Client, IdleStart};
use crate::command::{self, Command, expand, pairs, quote, top_uids, uid_sets};
use crate::error::{
    may_blame_a_message, needs_mailbox, no_connection, protocol, refusal, unsupported,
};
use crate::response::{self, Code, Completion, Response, Status};
use crate::search::Return;
use crate::transport::Link;
use crate::url::{self, Origin};
use crate::{datetime, decode, login, mailbox, message, search, store, utf7};

/// Sent after login to servers that advertise `ID` (RFC 2971). NetEase's
/// (163, 126, yeah) answer `SELECT` with "Unsafe Login" until the client
/// has said who it is.
const IDENTIFY: &str = concat!(
    "ID (\"name\" \"FluxMail\" \"version\" \"",
    env!("CARGO_PKG_VERSION"),
    "\")"
);

/// The longest an IDLE lasts. RFC 2177 has clients end it and start again
/// at least every 29 minutes: a server may drop one that stays silent
/// longer. An engine that asks for more gets this.
const MAX_IDLE: Duration = Duration::from_secs(29 * 60);

/// Sockets refuse a read timeout of zero.
const MIN_IDLE: Duration = Duration::from_millis(1);

/// How many `STATUS` commands go out together before their answers are
/// read: a usual folder tree in one round trip, and few enough that
/// neither side's buffers fill while the other is still writing.
pub(crate) const STATUS_BATCH: usize = 50;

/// The annotation (METADATA, RFC 5464) that keeps a mailbox's color for
/// FluxMail: the text color and the background, joined by a comma.
pub(crate) const COLOR_ENTRY: &str = "/private/vendor/fluxmail/color";

/// The annotation some servers and clients keep a mailbox's background in.
pub(crate) const PLAIN_COLOR_ENTRY: &str = "/private/color";

/// A session the engine drives. Every method is a few commands; none
/// retries, and one that returns [`RemoteErrorKind::Unreachable`] means the
/// connection is gone.
pub(crate) struct ImapSession {
    client: Client,
    link: Arc<Link>,
    features: SessionFeatures,
    /// Whether the server is using IMAP4rev2 semantics on this connection.
    rev2: bool,
    /// The mailbox the server has selected for this connection. `None`
    /// before the first select and after any failure: the server may then
    /// have none selected either.
    selected: Option<Selected>,
    /// Whether `NOTIFY` is set (RFC 5465).
    notify: bool,
    /// Mailboxes the server reported changes in that no
    /// [`wait_changes`](MailSession::wait_changes) has returned yet.
    changed: Vec<String>,
    /// Whether the server reported a change of the folder tree
    /// (`MailboxName`, `SubscriptionChange`) that no
    /// [`wait_changes`](MailSession::wait_changes) has returned yet.
    folders_changed: bool,
    /// Whether the server states APPENDLIMIT mailbox by mailbox (RFC 7889,
    /// the capability without a number): `STATUS (APPENDLIMIT)` tells it.
    append_limit_per_mailbox: bool,
    /// The most messages the server processes in one command
    /// (`MESSAGELIMIT`, RFC 9738).
    message_limit: Option<usize>,
    /// The server refused `LSUB` on this connection, which is not sent
    /// again.
    lsub_refused: bool,
    /// The server refused to search by uid on this connection: the uids
    /// are fetched instead.
    search_by_fetch: bool,
    /// What `STATUS (APPENDLIMIT)` said of each mailbox asked about.
    append_limits: HashMap<String, Option<u64>>,
    /// The prefixes of the other-users and shared namespaces (RFC 2342):
    /// asked once, when the first listing needs them.
    foreign: Option<Vec<String>>,
    /// Who the account is on this server, which the URLs of URLAUTH name;
    /// `None` when the login does not say (a client certificate).
    origin: Option<Origin>,
}

/// What the session knows of its selected mailbox.
struct Selected {
    /// The name as the server lists it.
    remote: String,
    /// The UIDVALIDITY that `SELECT` reported for it.
    uid_validity: u32,
    /// Messages in it, which anchors "the newest N". Starts as the count
    /// `SELECT` reported and follows the `EXISTS`, `EXPUNGE` and `VANISHED`
    /// answers that arrive with later commands; `None` when it was lost.
    exists: Option<u32>,
    /// What the mailbox keeps from one connection to the next
    /// (`PERMANENTFLAGS`); `None` when the server did not say.
    permanent: Option<Permanent>,
}

/// The flags and keywords a mailbox keeps (`PERMANENTFLAGS`).
struct Permanent {
    flags: Vec<String>,
    /// Whether it also keeps keywords it has not seen yet (`\*`).
    new_keywords: bool,
}

impl Permanent {
    fn keeps(&self, keyword: &str) -> bool {
        self.new_keywords
            || self
                .flags
                .iter()
                .any(|flag| flag.eq_ignore_ascii_case(keyword))
    }
}

impl ImapSession {
    pub(crate) fn new(client: Client, link: Arc<Link>) -> Self {
        Self {
            client,
            link,
            features: SessionFeatures::default(),
            rev2: false,
            selected: None,
            notify: false,
            changed: Vec::new(),
            folders_changed: false,
            append_limit_per_mailbox: false,
            message_limit: None,
            lsub_refused: false,
            search_by_fetch: false,
            append_limits: HashMap::new(),
            foreign: None,
            origin: None,
        }
    }

    /// Tells the session who the account is on `host:port`, so that it can
    /// name the account in the URLs of URLAUTH. An empty `user` (a client
    /// certificate login) leaves it unknown.
    pub(crate) fn set_origin(&mut self, user: &str, host: &str, port: u16) {
        self.origin = (!user.is_empty()).then(|| Origin {
            user: user.to_owned(),
            host: host.to_owned(),
            port,
        });
    }

    /// Learns what the server offers, switches on what the session uses
    /// (compression, QRESYNC, UTF8=ACCEPT, UIDONLY), then tells the server who the
    /// client is when it asks to know. A server that refuses any of that is
    /// not an error: only a lost connection is.
    pub(crate) fn introduce(
        &mut self,
        announced: Option<login::Capabilities>,
    ) -> Result<(), RemoteError> {
        // What the login completion or the greeting announced stands for
        // the answer to a `CAPABILITY` that would cost a round trip.
        let capabilities = match announced {
            Some(capabilities) => capabilities,
            None => {
                let answer = self.exec(&Command::new("CAPABILITY"))?;
                login::capabilities_in(&answer)
            }
        };
        self.features = capabilities.features();
        self.append_limit_per_mailbox = capabilities.has("APPENDLIMIT");
        self.message_limit = capabilities
            .number("MESSAGELIMIT")
            .and_then(|limit| usize::try_from(limit).ok())
            .filter(|limit| *limit > 0);

        if capabilities.has("COMPRESS=DEFLATE") {
            let answer = self.exchange(&Command::new("COMPRESS DEFLATE"))?;
            if answer.completion.status == Status::Ok {
                // The answer ended the plain stream: everything after it is
                // compressed in both directions.
                self.client.start_compression();
                self.features.compress = true;
            }
        }
        if capabilities.has("ID") {
            self.exchange(&Command::new(IDENTIFY))?;
        }
        let mut enable = Vec::new();
        if capabilities.has("IMAP4rev2") {
            if capabilities.has("IMAP4rev1") {
                // With both offered the client chooses (RFC 9051 section
                // 7.2.1): ENABLE IMAP4rev2 takes the newer protocol.
                enable.push("IMAP4rev2");
            } else {
                self.rev2 = true;
            }
        }
        if capabilities.has("QRESYNC") {
            enable.push("QRESYNC");
        }
        // A server that takes only UTF-8 (RFC 6855) must be told that the
        // client does too, or it refuses the names it would otherwise
        // get in modified UTF-7.
        let utf8_only = capabilities.has("UTF8=ONLY");
        if capabilities.has("UTF8=ACCEPT") || utf8_only {
            enable.push("UTF8=ACCEPT");
        }
        // UIDONLY (RFC 9586): once on, the server numbers messages by uid
        // alone, so the session must never send a message number.
        if capabilities.has("UIDONLY") {
            enable.push("UIDONLY");
        }
        if !enable.is_empty() {
            let answer = self.exchange(&Command::new("ENABLE").arg(&enable.join(" ")))?;
            if answer.completion.status == Status::Ok {
                for line in &answer.untagged {
                    if let Some(Response::Enabled(names)) = response::parse(line) {
                        let has = |name: &str| names.iter().any(|enabled| enabled == name);
                        self.rev2 |= has("IMAP4REV2");
                        self.features.qresync |= has("QRESYNC");
                        self.features.utf8_accept |= has("UTF8=ACCEPT");
                        self.features.uidonly |= has("UIDONLY");
                    }
                }
            }
        }
        if utf8_only && !(self.features.utf8_accept || self.rev2) {
            return Err(protocol(
                "the server takes only UTF-8 (UTF8=ONLY) but did not enable UTF8=ACCEPT, \
so mailbox names cannot be exchanged with it",
            ));
        }
        if self.rev2 {
            // RFC 9051 appendix E: what IMAP4rev2 folds into the base
            // protocol is there without being offered. LIST replaces the
            // obsolete LSUB, and a server that speaks IMAP4rev2 takes
            // literals of 4096 bytes without a go-ahead (LITERAL-).
            self.features.uid_move = true;
            self.features.uidplus = true;
            self.features.list_extended = true;
            self.features.list_status = true;
            self.features.special_use = true;
            self.features.namespace = true;
            self.features.esearch = true;
            self.features.idle = true;
            self.features.binary = true;
            self.features.unselect = true;
            self.features.literal_minus = true;
            self.features.status_size = true;
        }
        self.client
            .set_literals(self.features.literal_plus, self.features.literal_minus);
        Ok(())
    }

    /// Fails at once once another thread has interrupted the session.
    fn check_open(&self) -> Result<(), RemoteError> {
        if self.link.interrupted() {
            return Err(interrupted());
        }
        Ok(())
    }

    /// What a failed command does to the session: the selected mailbox is
    /// forgotten (the server may have none selected either), and a failure
    /// caused by another thread's interrupt says so.
    fn failed(&mut self, error: RemoteError) -> RemoteError {
        self.selected = None;
        if self.link.interrupted() {
            interrupted()
        } else {
            error
        }
    }

    /// Sends `command` and returns its answer whatever the status.
    fn exchange(&mut self, command: &Command<'_>) -> Result<Answer, RemoteError> {
        self.check_open()?;
        match self.client.command(command) {
            Ok(answer) => {
                self.track(&answer.untagged, command);
                Ok(answer)
            }
            Err(error) => Err(self.failed(error)),
        }
    }

    /// Whether `error` is the server's answer to one command only: it
    /// refused it or put it off, and takes the next one.
    fn spares_others(&self, error: &RemoteError) -> bool {
        self.check_open().is_ok() && (error.is_refusal() || error.kind == RemoteErrorKind::Deferred)
    }

    /// Sends `command` and returns its answer when the server said `OK`.
    fn exec(&mut self, command: &Command<'_>) -> Result<Answer, RemoteError> {
        let answer = self.exchange(command)?;
        answer.ok().map_err(|error| self.failed(error))
    }

    /// Sends all `commands` before reading an answer, and returns every
    /// answer whatever its status.
    fn exec_each(&mut self, commands: &[Command<'_>]) -> Result<Vec<Answer>, RemoteError> {
        self.check_open()?;
        let answers = match self.client.pipeline(commands) {
            Ok(answers) => answers,
            Err(error) => return Err(self.failed(error)),
        };
        for (answer, command) in answers.iter().zip(commands) {
            self.track(&answer.untagged, command);
        }
        Ok(answers)
    }

    /// Sends all `commands` before reading an answer; every one must be
    /// `OK`.
    fn exec_all(&mut self, commands: &[Command<'_>]) -> Result<Vec<Answer>, RemoteError> {
        let answers = self.exec_each(commands)?;
        let mut checked = Vec::with_capacity(answers.len());
        for answer in answers {
            checked.push(answer.ok().map_err(|error| self.failed(error))?);
        }
        Ok(checked)
    }

    /// What the unsolicited answers of a command tell: the size of the
    /// selected mailbox, which `fetch_newest` counts from, and with NOTIFY
    /// set, the mailboxes that changed. A command's own answers do not
    /// count as news: `FETCH` answers to a `FETCH`, `STATUS` to a `STATUS`,
    /// the `EXISTS` of a `SELECT`.
    fn track(&mut self, untagged: &[Vec<u8>], command: &Command<'_>) {
        let fetching = command.is("FETCH")
            || command.is("UID FETCH")
            || command.is("STORE")
            || command.is("UID STORE");
        let reporting = !(command.is("SELECT") || command.is("EXAMINE"));
        let asking_status = command.is("STATUS") || command.is("LIST") || command.is("LSUB");
        for line in untagged {
            if let Some((number, word)) = response::numeric(line) {
                if word.eq_ignore_ascii_case(b"EXISTS") {
                    if let Some(selected) = &mut self.selected {
                        selected.exists = Some(number);
                    }
                    self.report_selected(reporting);
                } else if word.eq_ignore_ascii_case(b"EXPUNGE") {
                    if let Some(selected) = &mut self.selected {
                        selected.exists = selected.exists.map(|count| count.saturating_sub(1));
                    }
                    self.report_selected(true);
                } else if word.eq_ignore_ascii_case(b"FETCH")
                    || word.eq_ignore_ascii_case(b"UIDFETCH")
                {
                    self.report_selected(!fetching);
                }
                continue;
            }
            let named = line
                .get(2)
                .is_some_and(|byte| matches!(byte.to_ascii_uppercase(), b'V' | b'S' | b'L'));
            if !named {
                continue;
            }
            match response::parse(line) {
                Some(Response::Vanished {
                    earlier: false,
                    uids,
                }) => {
                    let gone: u32 = uids
                        .iter()
                        .map(|range| range.end().saturating_sub(*range.start()).saturating_add(1))
                        .fold(0, u32::saturating_add);
                    if let Some(selected) = &mut self.selected {
                        selected.exists = selected.exists.map(|count| count.saturating_sub(gone));
                    }
                    self.report_selected(true);
                }
                Some(Response::Status(data)) if !asking_status => {
                    self.report(mailbox::key(&data.mailbox).to_owned());
                }
                // A mailbox the server lists though no command asked it to:
                // NOTIFY's `MailboxName` and `SubscriptionChange`.
                Some(Response::List(_)) if !asking_status => self.report_folders(),
                _ => {}
            }
        }
    }

    /// Notes a change in the selected mailbox, when NOTIFY is set.
    fn report_selected(&mut self, news: bool) {
        if news
            && self.notify
            && let Some(selected) = &self.selected
        {
            let remote = mailbox::key(&selected.remote).to_owned();
            self.report(remote);
        }
    }

    fn report(&mut self, remote: String) {
        if self.notify && !self.changed.contains(&remote) {
            self.changed.push(remote);
        }
    }

    fn report_folders(&mut self) {
        if self.notify {
            self.folders_changed = true;
        }
    }

    /// Hands over what was reported since the last call.
    fn take_notified(&mut self) -> Notified {
        Notified {
            mailboxes: std::mem::take(&mut self.changed),
            folders: std::mem::take(&mut self.folders_changed),
        }
    }

    /// Messages in the selected mailbox, asking the server again when the
    /// count was lost.
    fn exists(&mut self) -> Result<u32, RemoteError> {
        match &self.selected {
            None => Err(protocol("no mailbox is selected")),
            Some(Selected {
                exists: Some(exists),
                ..
            }) => Ok(*exists),
            Some(Selected {
                remote,
                exists: None,
                ..
            }) => {
                let remote = remote.clone();
                Ok(self.select(&remote)?.exists)
            }
        }
    }

    fn utf8_mailboxes(&self) -> bool {
        self.rev2 || self.features.utf8_accept
    }

    /// The name of a mailbox as this session sends it: modified UTF-7
    /// unless the server takes UTF-8.
    fn server_name(&self, name: &str) -> String {
        if self.utf8_mailboxes() {
            name.to_owned()
        } else {
            utf7::encode(name)
        }
    }

    /// The uids a `SEARCH` answer lists, as ascending disjoint ranges.
    fn ranges_of(answer: &Answer) -> Vec<RangeInclusive<Uid>> {
        let mut found: Vec<RangeInclusive<Uid>> = Vec::new();
        for line in &answer.untagged {
            match response::parse(line) {
                Some(Response::Search(numbers)) => {
                    found.extend(numbers.into_iter().map(|uid| uid..=uid));
                }
                Some(Response::Esearch(data)) => found.extend(data.all),
                _ => {}
            }
        }
        merged(found)
    }

    /// Whether the server refused a command for the number of messages it
    /// names, under its message limit.
    fn over_limit(&self, completion: &Completion) -> bool {
        self.message_limit.is_some()
            && completion.status == Status::No
            && match &completion.code {
                Some(Code::MessageLimit(_)) => true,
                Some(Code::Other(name)) => name == "LIMIT",
                _ => false,
            }
    }

    /// The lowest uid the server got to in `answers`, when it stopped there
    /// at its message limit (RFC 9738). It works from the highest uid down
    /// and names where it stopped, in the completion or in an untagged
    /// status. One that only says that a limit was reached (`NO [LIMIT]`,
    /// as Yahoo may) got to the lowest of the highest `limit` it answered,
    /// when it answered that many: with fewer it stopped for another reason,
    /// or refused the command whole, and where it got to is not known.
    fn reached(&self, answers: &[Vec<u8>], completion: &Completion) -> Option<Uid> {
        if let Some(Code::MessageLimit(Some(uid))) = completion.code {
            return Some(uid);
        }
        // Only a status line starts `* O` or `* N`.
        let named = answers
            .iter()
            .filter(|line| matches!(line.get(2), Some(b'O' | b'o' | b'N' | b'n')))
            .find_map(|line| match response::parse(line)? {
                Response::State(Completion {
                    code: Some(Code::MessageLimit(uid)),
                    ..
                }) => uid,
                _ => None,
            });
        if named.is_some() {
            return named;
        }
        let limit = self.message_limit?;
        if !self.over_limit(completion) {
            return None;
        }
        let mut answered = Vec::new();
        for line in answers {
            match response::parse(line) {
                Some(Response::Search(numbers)) => {
                    answered.extend(numbers.into_iter().map(|uid| uid..=uid));
                }
                Some(Response::Esearch(data)) => answered.extend(data.all),
                Some(Response::Fetch(fetch)) => {
                    answered.extend(fetch.uid.map(|uid| uid..=uid));
                }
                _ => {}
            }
        }
        let top = top_uids(&merged(answered), limit);
        top.first().copied().filter(|_| top.len() == limit)
    }

    /// Sends `first`, a `UID FETCH` or `UID SEARCH` of uids from `floor`
    /// on. Where the server stops part-way at its message limit, sends the
    /// command `below` gives for the uids from `floor` to the highest one
    /// left, until it got through or `enough` says the answers suffice.
    /// Returns every untagged answer with the last completion, which is
    /// `OK` when nothing wanted was left out.
    fn exchange_paged<'a>(
        &mut self,
        first: &Command<'a>,
        floor: Uid,
        below: impl Fn(Uid) -> Command<'a>,
        enough: impl Fn(&[Vec<u8>]) -> bool,
    ) -> Result<Answer, RemoteError> {
        let mut answer = self.exchange(first)?;
        let mut page = 0;
        let mut top = Uid::MAX;
        while let Some(reached) = self.reached(
            answer.untagged.get(page..).unwrap_or_default(),
            &answer.completion,
        ) {
            if reached <= floor.max(1) || enough(&answer.untagged) {
                answer.completion.status = Status::Ok;
                break;
            }
            if reached > top {
                return Err(self.failed(protocol(
                    "the server's message limit stopped it above the uids it was asked for",
                )));
            }
            top = reached - 1;
            let next = self.exchange(&below(top))?;
            page = answer.untagged.len();
            answer.untagged.extend(next.untagged);
            answer.completion = next.completion;
        }
        Ok(answer)
    }

    fn search_while(
        &mut self,
        criteria: &SearchCriteria,
        waiting: &dyn Fn() -> bool,
    ) -> Result<Vec<Uid>, RemoteError> {
        let search = search::command(criteria, self.features, Return::All)?;
        let answer = self.search_paged_while(&search.command, usize::MAX, waiting)?;
        if !waiting() {
            return Ok(Vec::new());
        }
        let found = expand(&Self::ranges_of(&answer))?;
        let Some(wanted) = search.attachments else {
            return Ok(found);
        };
        // The server cannot search for attachments: read the structures.
        let commands: Vec<Command<'_>> = self
            .sets(&found)
            .iter()
            .map(|set| Command::new("UID FETCH").arg(set).arg("BODYSTRUCTURE"))
            .collect();
        let mut with_attachments: HashSet<Uid> = HashSet::new();
        for answer in self.exec_all(&commands)? {
            for line in &answer.untagged {
                if let Some(Response::Fetch(fetch)) = response::parse(line)
                    && let (Some(uid), Some(structure)) = (fetch.uid, &fetch.structure)
                    && structure.has_attachments()
                {
                    with_attachments.insert(uid);
                }
            }
        }
        Ok(found
            .into_iter()
            .filter(|uid| with_attachments.contains(uid) == wanted)
            .collect())
    }

    /// The answers of a `UID SEARCH`, paged under a message limit until
    /// `wanted` uids are found or none are left: the uids below are asked
    /// for with the key `UID` added to `search`.
    fn search_paged(&mut self, search: &Command<'_>, wanted: usize) -> Result<Answer, RemoteError> {
        self.search_paged_while(search, wanted, &|| true)
    }

    fn search_paged_while(
        &mut self,
        search: &Command<'_>,
        wanted: usize,
        waiting: &dyn Fn() -> bool,
    ) -> Result<Answer, RemoteError> {
        let answer = self.exchange_paged(
            search,
            1,
            |top| search.clone().arg(&format!("UID 1:{top}")),
            |lines| {
                if !waiting() {
                    return true;
                }
                wanted < usize::MAX
                    && lines
                        .iter()
                        .map(|line| match response::parse(line) {
                            Some(Response::Search(numbers)) => numbers.len(),
                            Some(Response::Esearch(data)) => {
                                data.all.iter().map(|range| range.clone().count()).sum()
                            }
                            _ => 0,
                        })
                        .sum::<usize>()
                        >= wanted
            },
        )?;
        answer.ok().map_err(|error| self.failed(error))
    }

    /// The uids the server has in `uids`, by `UID SEARCH`, compact when the
    /// server can. A server that refuses to search by uid (Alibaba) is asked
    /// to `FETCH` them instead, then and for the rest of the session. A
    /// range without an end is sent as `n:*`: QQ Mail refuses the largest
    /// uid as a number.
    fn search_range(
        &mut self,
        uids: &RangeInclusive<Uid>,
    ) -> Result<Vec<RangeInclusive<Uid>>, RemoteError> {
        let (start, end) = (*uids.start(), *uids.end());
        let set = |top: Uid| {
            if top == Uid::MAX {
                format!("{start}:*")
            } else {
                format!("{start}:{top}")
            }
        };
        // `n:*` names the newest message even when its uid is below `n`.
        let clipped = |found: Vec<RangeInclusive<Uid>>| {
            found
                .into_iter()
                .map(|found| *found.start().max(&start)..=*found.end().min(&end))
                .filter(|found| !found.is_empty())
                .collect()
        };
        if !self.search_by_fetch {
            let esearch = self.features.esearch;
            let search = |top: Uid| {
                let mut command = Command::new("UID SEARCH");
                if esearch {
                    command = command.arg("RETURN (ALL)");
                }
                command.arg("UID").arg(&set(top))
            };
            let answer = self.exchange_paged(&search(end), start, search, |_| false)?;
            match refusal(&answer.completion) {
                None => return Ok(clipped(Self::ranges_of(&answer))),
                Some(error) if error.kind == RemoteErrorKind::Protocol => {
                    self.search_by_fetch = true;
                }
                Some(error) => return Err(self.failed(error)),
            }
        }
        let fetch = |top: Uid| Command::new("UID FETCH").arg(&set(top)).arg("(UID)");
        let answer = self.exchange_paged(&fetch(end), start, fetch, |_| false)?;
        let answer = answer.ok().map_err(|error| self.failed(error))?;
        let found = answer
            .untagged
            .iter()
            .filter_map(|line| match response::parse(line) {
                Some(Response::Fetch(fetch)) => fetch.uid.map(|uid| uid..=uid),
                _ => None,
            })
            .collect();
        Ok(clipped(merged(found)))
    }

    /// `uids` as the sets commands take, none naming more messages than the
    /// server processes in one command.
    fn sets(&self, uids: &[Uid]) -> Vec<String> {
        match self.message_limit {
            Some(limit) if uids.len() > limit => {
                let mut sorted = uids.to_vec();
                sorted.sort_unstable();
                sorted.dedup();
                sorted.chunks(limit).flat_map(uid_sets).collect()
            }
            _ => uid_sets(uids),
        }
    }

    /// `COPYUID` of an answer: the code of an untagged `OK` (what `MOVE`
    /// sends) or of the tagged completion (`COPY`), for the `sent` messages
    /// of the command at most.
    fn copied(answer: &Answer, sent: usize) -> Option<CopyUid> {
        let from_untagged = answer.untagged.iter().find_map(|line| {
            match response::parse(line) {
                Some(Response::State(completion)) => completion.code,
                _ => None,
            }
            .filter(|code| matches!(code, Code::CopyUid { .. }))
        });
        match from_untagged.or_else(|| answer.completion.code.clone()) {
            Some(Code::CopyUid {
                uid_validity,
                from,
                to,
            }) => {
                let pairs = pairs(&from, &to, sent);
                (uid_validity != 0 && !pairs.is_empty()).then_some(CopyUid {
                    uid_validity,
                    pairs,
                })
            }
            _ => None,
        }
    }

    /// Sends `command` for each of `sets`, which name `count` messages.
    fn transfer_uids(
        &mut self,
        command: &str,
        sets: &[String],
        count: usize,
        to: &str,
    ) -> Result<Option<CopyUid>, RemoteError> {
        let mut mapped: Option<CopyUid> = None;
        let mut conflicting = false;
        for set in sets {
            let answer = self.exec_or_create(&Command::new(command).arg(set).mailbox(to)?, to)?;
            let known = mapped.as_ref().map_or(0, |mapped| mapped.pairs.len());
            let Some(mut next) = Self::copied(&answer, count.saturating_sub(known)) else {
                continue;
            };
            match &mut mapped {
                Some(first) if first.uid_validity == next.uid_validity => {
                    first.pairs.append(&mut next.pairs);
                }
                Some(_) => conflicting = true,
                None => mapped = Some(next),
            }
        }
        // A destination recreated between commands has no single UID space
        // covering the whole operation.
        Ok(mapped.filter(|_| !conflicting))
    }

    /// Makes sure that expunging exactly `uids` is possible before anything
    /// is sent that changes a message. With UIDPLUS (or IMAP4rev2) that is
    /// `UID EXPUNGE`. Without it only a plain `EXPUNGE` is left, which
    /// removes every message marked `\Deleted`: it is safe only when the
    /// mailbox holds none but `uids` (`UID SEARCH DELETED`); otherwise it is
    /// refused, so that no message the person did not ask about goes.
    fn ensure_exact_expunge(&mut self, uids: &[Uid]) -> Result<(), RemoteError> {
        if self.features.uidplus {
            return Ok(());
        }
        let answer = self.search_paged(&Command::new("UID SEARCH").arg("DELETED"), usize::MAX)?;
        let wanted: HashSet<Uid> = uids.iter().copied().collect();
        if expand(&Self::ranges_of(&answer))?
            .iter()
            .all(|uid| wanted.contains(uid))
        {
            Ok(())
        } else {
            Err(protocol(
                "the server does not support UID EXPUNGE, and the mailbox holds other \
messages marked \\Deleted, which a plain EXPUNGE would remove too",
            ))
        }
    }

    /// Writes the Gmail labels `updates` add and remove (`X-GM-LABELS`):
    /// the keywords that are not flags (`\...`) and not reserved control
    /// keywords. `IMPORTANT` is Gmail's `\Important` label, so a keyword
    /// read from that system label is written back as the same label.
    /// Returns the commands that failed, as [`FlagsLeft::failed`].
    fn store_labels(
        &mut self,
        updates: &[FlagUpdate],
    ) -> Result<Vec<(Vec<Uid>, RemoteError)>, RemoteError> {
        let mut failed = Vec::new();
        let mut groups: BTreeMap<(Vec<String>, Vec<String>), Vec<Uid>> = BTreeMap::new();
        for update in updates {
            let labels = |names: &[String]| {
                let mut labels: Vec<String> = names
                    .iter()
                    .filter_map(|name| {
                        if name.eq_ignore_ascii_case("IMPORTANT") {
                            Some(String::from("\\Important"))
                        } else if is_label(name) {
                            Some(name.clone())
                        } else {
                            None
                        }
                    })
                    .collect();
                labels.sort_unstable();
                labels.dedup();
                labels
            };
            let (add, remove) = (
                labels(&update.add_keywords),
                labels(&update.remove_keywords),
            );
            if !add.is_empty() || !remove.is_empty() {
                groups.entry((add, remove)).or_default().push(update.uid);
            }
        }
        for ((add, remove), uids) in groups {
            for (operation, labels) in [("-X-GM-LABELS", &remove), ("+X-GM-LABELS", &add)] {
                if labels.is_empty() {
                    continue;
                }
                let names = labels
                    .iter()
                    .map(|label| quote(&self.server_name(label)))
                    .collect::<Result<Vec<_>, _>>()?
                    .join(" ");
                let commands: Vec<Command<'_>> = self
                    .sets(&uids)
                    .iter()
                    .map(|set| {
                        Command::new("UID STORE")
                            .arg(set)
                            .arg(&format!("{operation} ({names})"))
                    })
                    .collect();
                match self.exec_all(&commands) {
                    Ok(_) => {}
                    Err(error) if self.spares_others(&error) => {
                        failed.push((uids, error));
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(failed)
    }

    /// Carries out one batch of [`store_flags`](MailSession::store_flags),
    /// adding the flags `add`: the uids the server refused because they
    /// changed since.
    fn store_batch(
        &mut self,
        batch: &store::Batch,
        add: &[String],
    ) -> Result<Vec<Uid>, RemoteError> {
        let unchanged = batch.unchanged_since.filter(|_| self.features.condstore);
        if batch.remove.is_empty() {
            return self.store_operation(&batch.uids, "+FLAGS.SILENT", add, unchanged);
        }
        // Clearing goes first and carries the condition; what the server
        // refused is left alone by the adding that follows, which would fail
        // the same way after the clearing changed the message.
        let skipped =
            self.store_operation(&batch.uids, "-FLAGS.SILENT", &batch.remove, unchanged)?;
        if !add.is_empty() {
            let targets: Vec<Uid> = batch
                .uids
                .iter()
                .copied()
                .filter(|uid| !skipped.contains(uid))
                .collect();
            if !targets.is_empty() {
                self.store_operation(&targets, "+FLAGS.SILENT", add, None)?;
            }
        }
        Ok(skipped)
    }

    /// Marks and expunges only the requested UIDs. The caller has made sure
    /// of that with [`ensure_exact_expunge`](Self::ensure_exact_expunge)
    /// before sending any mutating command.
    fn delete_marked(&mut self, sets: &[String]) -> Result<(), RemoteError> {
        if !self.features.uidplus {
            let mut commands: Vec<Command<'_>> = sets
                .iter()
                .map(|set| {
                    Command::new("UID STORE")
                        .arg(set)
                        .arg("+FLAGS.SILENT (\\Deleted)")
                })
                .collect();
            commands.push(Command::new("EXPUNGE"));
            return self.exec_all(&commands).map(drop);
        }
        for set in sets {
            let mark = Command::new("UID STORE")
                .arg(set)
                .arg("+FLAGS.SILENT (\\Deleted)");
            let remove = Command::new("UID EXPUNGE").arg(set);
            self.exec_all(&[mark, remove])?;
        }
        Ok(())
    }

    /// One `STORE` operation over `uids`: the uids the server refused
    /// because they changed after `unchanged_since`.
    fn store_operation(
        &mut self,
        uids: &[Uid],
        operation: &str,
        flags: &[String],
        unchanged_since: Option<u64>,
    ) -> Result<Vec<Uid>, RemoteError> {
        let modifier = unchanged_since
            .map(|mod_seq| format!("(UNCHANGEDSINCE {mod_seq}) "))
            .unwrap_or_default();
        let commands: Vec<Command<'_>> = self
            .sets(uids)
            .iter()
            .map(|set| {
                Command::new("UID STORE")
                    .arg(set)
                    .arg(&format!("{modifier}{operation} ({})", flags.join(" ")))
            })
            .collect();
        let mut refused = Vec::new();
        for answer in self.exec_all(&commands)? {
            if let Some(Code::Modified(ranges)) = &answer.completion.code {
                refused.extend(expand(ranges)?);
            }
        }
        Ok(refused)
    }

    /// The envelopes of the messages with these `uids` (at least one), one
    /// pipelined `UID FETCH` per set, uid ascending.
    fn envelopes_of(&mut self, uids: &[Uid]) -> Result<Vec<RemoteMessage>, RemoteError> {
        let (mut messages, refused) = self.fetch_envelopes(uids)?;
        if let Some(refused) = refused {
            self.salvage(&mut messages, uids, refused)?;
        }
        messages.sort_unstable_by_key(|message| message.uid);
        messages.dedup_by_key(|message| message.uid);
        Ok(messages)
    }

    /// One pipelined `UID FETCH` of envelopes per set of `uids`: what
    /// arrived, and the refusal of a `NO` that may blame one of the messages.
    /// Any other refusal fails.
    fn fetch_envelopes(
        &mut self,
        uids: &[Uid],
    ) -> Result<(Vec<RemoteMessage>, Option<RemoteError>), RemoteError> {
        let items = message::envelope_items(self.features);
        let commands: Vec<Command<'_>> = self
            .sets(uids)
            .iter()
            .map(|set| Command::new("UID FETCH").arg(set).arg(&items))
            .collect();
        let mut messages = Vec::with_capacity(uids.len());
        let mut refused = None;
        for answer in self.exec_each(&commands)? {
            messages.extend(message::envelopes(
                &answer,
                Uid::MIN,
                self.features.utf8_accept,
            ));
            if let Some(error) = refusal(&answer.completion) {
                if !may_blame_a_message(&answer.completion) {
                    return Err(self.failed(error));
                }
                refused = Some(error);
            }
        }
        Ok((messages, refused))
    }

    /// The server answered `NO` to a `FETCH` of the envelopes of `wanted`,
    /// which one message it cannot read can cause (Gmail). Asks again for
    /// those that did not arrive, splitting them until each one it cannot
    /// give stands alone: that one is left out, as if unanswered. Fails with
    /// `refused` when the server gives no envelope at all.
    fn salvage(
        &mut self,
        messages: &mut Vec<RemoteMessage>,
        wanted: &[Uid],
        refused: RemoteError,
    ) -> Result<(), RemoteError> {
        if wanted.is_empty() && messages.is_empty() {
            return Err(self.failed(refused));
        }
        let answered: HashSet<Uid> = messages.iter().map(|message| message.uid).collect();
        let missing = wanted
            .iter()
            .copied()
            .filter(|uid| !answered.contains(uid))
            .collect();
        let mut serves = !messages.is_empty();
        let mut pending: Vec<Vec<Uid>> = vec![missing];
        while let Some(mut batch) = pending.pop() {
            if batch.is_empty() {
                continue;
            }
            let (found, still_refused) = self.fetch_envelopes(&batch)?;
            let arrived: HashSet<Uid> = found.iter().map(|message| message.uid).collect();
            serves |= !arrived.is_empty();
            let asked = batch.len();
            batch.retain(|uid| !arrived.contains(uid));
            messages.extend(found);
            if still_refused.is_none() {
                continue;
            }
            if batch.len() < asked {
                pending.push(batch);
            } else if batch.len() > 1 {
                let rest = batch.split_off(batch.len() / 2);
                pending.push(rest);
                pending.push(batch);
            } else if !serves {
                serves = self.serves_another(wanted)?;
                if !serves {
                    return Err(self.failed(refused));
                }
            }
        }
        Ok(())
    }

    /// Whether the server gives the envelope of a message outside `refused`:
    /// its `NO` then blames messages, not the request.
    fn serves_another(&mut self, refused: &[Uid]) -> Result<bool, RemoteError> {
        let listed = self.search_range(&(1..=Uid::MAX))?;
        let refused: HashSet<Uid> = refused.iter().copied().collect();
        let other = listed
            .iter()
            .rev()
            .flat_map(|range| range.clone().rev())
            .find(|uid| !refused.contains(uid));
        match other {
            Some(other) => Ok(!self.fetch_envelopes(&[other])?.0.is_empty()),
            None => Ok(false),
        }
    }

    /// The `FETCH` for the sections of one message, and the sections as
    /// the answer holds them (decoded by the server when asked for
    /// `BINARY`), in the order of `parts`.
    fn sections(
        &mut self,
        uid: Uid,
        parts: &[&BodyPart],
        binary: bool,
    ) -> Result<Option<Vec<Option<Vec<u8>>>>, RemoteError> {
        let by_server: Vec<bool> = parts
            .iter()
            .map(|part| binary && server_decodes(part))
            .collect();
        let items: Vec<String> = parts
            .iter()
            .zip(&by_server)
            .map(|(part, by_server)| {
                let item = if *by_server {
                    "BINARY.PEEK"
                } else {
                    "BODY.PEEK"
                };
                format!("{item}[{}]", part.section)
            })
            .collect();
        let command = Command::new("UID FETCH")
            .arg(&uid.to_string())
            .arg(&format!("({})", items.join(" ")));
        let answer = self.exchange(&command)?;
        // A part the server cannot decode (RFC 3516): ask for it as stored.
        let unknown = matches!(
            &answer.completion.code,
            Some(Code::Other(name)) if name == "UNKNOWN-CTE"
        );
        if unknown && by_server.iter().any(|by_server| *by_server) {
            return Ok(None);
        }
        let answer = answer.ok().map_err(|error| self.failed(error))?;

        let mut contents: Vec<Option<Vec<u8>>> = parts.iter().map(|_| None).collect();
        for line in &answer.untagged {
            let Some(Response::Fetch(fetch)) = response::parse(line) else {
                continue;
            };
            if fetch.uid != Some(uid) {
                continue;
            }
            for ((part, by_server), content) in parts.iter().zip(&by_server).zip(&mut contents) {
                let section = part.section.to_ascii_uppercase();
                let found = if *by_server {
                    &fetch.binary
                } else {
                    &fetch.body
                };
                // A line without the section only reports other news of the
                // message, such as a flag another client set meanwhile.
                let Some((_, data)) = found.iter().find(|(have, _)| *have == section) else {
                    continue;
                };
                *content = data.as_deref().map(|data| {
                    if *by_server {
                        data.to_vec()
                    } else {
                        decode::decode(data, part.encoding)
                    }
                });
            }
        }
        Ok(Some(contents))
    }

    /// `exec`, and when the server says the mailbox is not there yet (`NO
    /// [TRYCREATE]`, RFC 3501), creates `remote` and sends `command` once
    /// more.
    fn exec_or_create(
        &mut self,
        command: &Command<'_>,
        remote: &str,
    ) -> Result<Answer, RemoteError> {
        let answer = self.exchange(command)?;
        if !needs_mailbox(&answer.completion) {
            return answer.ok().map_err(|error| self.failed(error));
        }
        self.exec(&Command::new("CREATE").mailbox(remote)?)?;
        self.exec(command)
    }

    /// What the `PERMANENTFLAGS` code of a `SELECT` answer says.
    fn permanent_of(answer: &Answer) -> Option<Permanent> {
        mailbox::of_selected(answer)
            .iter()
            .find_map(|line| match response::parse(line) {
                Some(Response::State(completion)) => match completion.code {
                    Some(Code::PermanentFlags {
                        flags,
                        new_keywords,
                    }) => Some(Permanent {
                        flags,
                        new_keywords,
                    }),
                    _ => None,
                },
                _ => None,
            })
    }

    /// The flags of `names` that the selected mailbox can keep: system
    /// flags always, a keyword only when the mailbox lists it among its
    /// permanent flags or takes new ones. One it cannot keep is left out,
    /// so that it does not fail the whole `STORE`.
    fn storable(&self, names: &[String]) -> Vec<String> {
        let permanent = self
            .selected
            .as_ref()
            .and_then(|selected| selected.permanent.as_ref());
        names
            .iter()
            .filter(|name| name.starts_with('\\') || permanent.is_none_or(|p| p.keeps(name)))
            .cloned()
            .collect()
    }

    /// Rights the server listed, in the letters of RFC 4314. An RFC 2086
    /// server knows only `c`, to create mailboxes and change them, and `d`,
    /// to delete and expunge messages.
    fn rights_from_server(&self, rights: String) -> String {
        if !self.features.acl_rfc2086 {
            return rights;
        }
        translate_rights(&rights, |right| match right {
            'c' => "kx",
            'd' => "te",
            _ => "",
        })
    }

    /// `rights`, with or without a leading `+` or `-`, in the letters the
    /// server knows: the reverse of [`Self::rights_from_server`].
    fn rights_for_server<'a>(&self, rights: &'a str) -> Cow<'a, str> {
        if !self.features.acl_rfc2086 {
            return Cow::Borrowed(rights);
        }
        Cow::Owned(translate_rights(rights, |right| match right {
            'k' | 'x' => "c",
            't' | 'e' => "d",
            _ => "",
        }))
    }

    fn require_acl(&self) -> Result<(), RemoteError> {
        if self.features.acl {
            Ok(())
        } else {
            Err(RemoteError::new(
                RemoteErrorKind::Unsupported,
                "the server does not offer ACL",
            ))
        }
    }

    /// What LIST-STATUS would have carried, for a server without it: the
    /// status of each selectable mailbox, one `STATUS` each, sent
    /// [`STATUS_BATCH`] at a time before an answer is read, so that the
    /// sync that lists the mailboxes and then needs every status pays a
    /// round trip per batch rather than one per mailbox. Answers are
    /// matched by the mailbox they name, not by their order. A mailbox the
    /// server refuses or leaves out keeps no status, nor does the selected
    /// one, which [`status`](MailSession::status) must leave or poll first:
    /// the engine asks for those one by one.
    fn add_statuses(&mut self, mailboxes: &mut [RemoteMailbox]) -> Result<(), RemoteError> {
        let selected = self
            .selected
            .as_ref()
            .map(|selected| mailbox::key(&selected.remote));
        let items = mailbox::status_items(self.features);
        let mut targets: Vec<&mut RemoteMailbox> = Vec::new();
        let mut commands: Vec<Command<'_>> = Vec::new();
        for listed in mailboxes.iter_mut() {
            if !listed.selectable || selected == Some(mailbox::key(&listed.remote)) {
                continue;
            }
            if let Ok(command) = Command::new("STATUS").mailbox(&listed.remote) {
                commands.push(command.arg(&items));
                targets.push(listed);
            }
        }
        for (batch, targets) in commands
            .chunks(STATUS_BATCH)
            .zip(targets.chunks_mut(STATUS_BATCH))
        {
            let statuses = mailbox::statuses(&self.exec_each(batch)?);
            for listed in targets {
                listed.status = statuses.get(mailbox::key(&listed.remote)).copied();
            }
        }
        Ok(())
    }

    /// The colors the account kept as annotations of its mailboxes
    /// (METADATA): one `GETMETADATA` for each selectable mailbox, sent
    /// together. A mailbox the server will not tell keeps no color.
    fn read_colors(
        &mut self,
        mailboxes: &mut [RemoteMailbox],
        listed: Option<HashMap<String, Option<MailboxColor>>>,
    ) -> Result<(), RemoteError> {
        if let Some(mut listed) = listed {
            for mailbox in mailboxes.iter_mut().filter(|mailbox| mailbox.selectable) {
                mailbox.color = listed.remove(mailbox::key(&mailbox.remote)).flatten();
            }
            return Ok(());
        }
        let mut asked = Vec::new();
        for mailbox in mailboxes.iter_mut().filter(|mailbox| mailbox.selectable) {
            if let Ok(command) = Command::new("GETMETADATA").mailbox(&mailbox.remote) {
                let entries = format!("({COLOR_ENTRY} {PLAIN_COLOR_ENTRY})");
                asked.push((mailbox, command.arg(&entries)));
            }
        }
        let commands: Vec<Command<'_>> = asked.iter().map(|(_, command)| command.clone()).collect();
        let answers = self.exec_each(&commands)?;
        for ((mailbox, _), answer) in asked.into_iter().zip(answers) {
            if answer.completion.status == Status::Ok {
                mailbox.color = color_of(&answer);
            }
        }
        Ok(())
    }
}

fn interrupted() -> RemoteError {
    no_connection("the session was interrupted")
}

/// `ranges` in order, those that touch joined.
fn merged(mut ranges: Vec<RangeInclusive<Uid>>) -> Vec<RangeInclusive<Uid>> {
    ranges.sort_unstable_by_key(|range| *range.start());
    let mut merged: Vec<RangeInclusive<Uid>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if *range.start() <= last.end().saturating_add(1) => {
                let end = *last.end().max(range.end());
                *last = *last.start()..=end;
            }
            _ => merged.push(range),
        }
    }
    merged
}

/// Whether a message's header section holds bytes beyond ASCII, which an
/// `APPEND` must then send as `UTF8 (...)` (RFC 6855).
fn header_is_utf8(raw: &[u8]) -> bool {
    let header_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or(raw.len());
    raw.get(..header_end)
        .is_some_and(|header| !header.is_ascii())
}

/// A `Message-ID` as a header search takes it. The search matches a
/// substring: the bracketed id, quoted. `None` for an id that a quoted
/// string cannot carry, which is not searched for.
fn quoted_id(id: &str) -> Option<String> {
    (id.is_ascii() && !id.contains(['"', '\\', '\r', '\n'])).then(|| format!("\"<{id}>\""))
}

/// The searches for the messages that are, or whose headers name, one of
/// `message_ids`: as many ids in each command as a server must take in one
/// line. An id that is too long for a command of its own is not searched
/// for.
fn thread_searches(message_ids: &[String]) -> Vec<Command<'static>> {
    let mut commands = Vec::new();
    let mut keys = String::new();
    let mut count = 0_usize;
    // `OR` takes two keys: n keys need n - 1 of them in front.
    let search = |keys: &str, count: usize| {
        Command::new("UID SEARCH")
            .raw(&" OR".repeat(count.saturating_sub(1)))
            .raw(keys)
    };
    for value in message_ids.iter().filter_map(|id| quoted_id(id)) {
        let fields = ["Message-ID", "References", "In-Reply-To"];
        let named: String = fields
            .iter()
            .map(|field| format!(" HEADER {field} {value}"))
            .collect();
        let ors = " OR"
            .len()
            .saturating_mul(count.saturating_add(fields.len()));
        if !keys.is_empty() && keys.len() + named.len() + ors > command::MAX_SET_BYTES {
            commands.push(search(&keys, count));
            keys.clear();
            count = 0;
        }
        if named.len() + " OR".len() * fields.len() > command::MAX_SET_BYTES {
            continue;
        }
        keys.push_str(&named);
        count += fields.len();
    }
    if count > 0 {
        commands.push(search(&keys, count));
    }
    commands
}

impl MailSession for ImapSession {
    fn features(&self) -> SessionFeatures {
        self.features
    }

    fn list(&mut self) -> Result<Vec<RemoteMailbox>, RemoteError> {
        let list = mailbox::list_command(self.features);
        self.check_open()?;
        let mut listed = None;
        let mut mailboxes = if self.features.list_extended {
            let answer = self.exec(&list)?;
            let mailboxes = mailbox::parse_list(&[&answer], self.utf8_mailboxes());
            listed = Some(answer);
            mailboxes
        } else {
            // Without LIST-EXTENDED the subscriptions are a second list,
            // which only tells which mailboxes to show.
            let mut commands = vec![list];
            if !self.lsub_refused {
                commands.push(mailbox::lsub_command());
            }
            let mut answers = self.exec_each(&commands)?.into_iter();
            let Some(list) = answers.next() else {
                return Err(protocol("the server sent no LIST answer"));
            };
            let list = list.ok().map_err(|error| self.failed(error))?;
            let lsub = answers.next().filter(|lsub| {
                let Some(error) = refusal(&lsub.completion) else {
                    return true;
                };
                self.lsub_refused = error.is_refusal();
                false
            });
            let answers: Vec<&Answer> = std::iter::once(&list).chain(&lsub).collect();
            let mut mailboxes = mailbox::parse_list(&answers, self.utf8_mailboxes());
            if lsub.is_none() {
                // What is subscribed is not known.
                for mailbox in &mut mailboxes {
                    mailbox.subscribed = None;
                }
            }
            mailboxes
        };
        if !self.features.list_status {
            self.add_statuses(&mut mailboxes)?;
        }
        // What the list itself carried (LIST-METADATA, LIST-MYRIGHTS) is not
        // asked for again mailbox by mailbox.
        let rights = (self.features.list_myrights && self.features.acl)
            .then(|| listed.as_ref().map(listed_rights))
            .flatten();
        let colors = (self.features.list_metadata && self.features.metadata)
            .then(|| listed.as_ref().map(listed_colors))
            .flatten();
        if self.features.namespace {
            self.mark_shared(&mut mailboxes, rights)?;
        }
        if self.features.metadata {
            self.read_colors(&mut mailboxes, colors)?;
        }
        Ok(mailboxes)
    }

    fn namespace(&mut self) -> Result<Namespaces, RemoteError> {
        if self.features.namespace {
            let answer = self.exec(&Command::new("NAMESPACE"))?;
            for line in &answer.untagged {
                if let Some(Response::Namespace(namespaces)) = response::parse(line) {
                    return Ok(namespaces);
                }
            }
            return Err(protocol("the server sent no NAMESPACE answer"));
        }
        // `LIST "" ""` answers with the hierarchy delimiter alone.
        let answer = self.exec(&Command::new("LIST").arg("\"\"").arg("\"\""))?;
        let delimiter = answer
            .untagged
            .iter()
            .find_map(|line| match response::parse(line) {
                Some(Response::List(entry)) => Some(entry.delimiter),
                _ => None,
            });
        Ok(Namespaces {
            personal: vec![Namespace {
                prefix: String::new(),
                delimiter: delimiter.flatten(),
            }],
            ..Namespaces::default()
        })
    }

    fn status(&mut self, remote: &str) -> Result<MailboxStatus, RemoteError> {
        let selected_same = self
            .selected
            .as_ref()
            .is_some_and(|selected| mailbox::key(&selected.remote) == mailbox::key(remote));
        if selected_same {
            // RFC 3501 section 6.3.10: STATUS SHOULD NOT be used to check for
            // new messages in the selected mailbox. Leave it when UNSELECT is
            // available; otherwise poll it with NOOP first so servers that
            // hold a session snapshot refresh their view.
            if self.features.unselect {
                self.exec(&Command::new("UNSELECT"))?;
                self.selected = None;
            } else {
                self.exec(&Command::new("NOOP"))?;
            }
        }
        let command = Command::new("STATUS")
            .mailbox(remote)?
            .arg(&mailbox::status_items(self.features));
        let answer = self.exec(&command)?;
        let mut status = mailbox::parse_status(&answer)?;
        if selected_same
            && let Some(exists) = self.selected.as_ref().and_then(|selected| selected.exists)
            && exists > status.exists
        {
            status.uid_next = None;
            status.exists = exists;
        }
        Ok(status)
    }

    fn select(&mut self, remote: &str) -> Result<SelectedMailbox, RemoteError> {
        self.selected = None;
        let mut command = Command::new("SELECT").mailbox(remote)?;
        if self.features.condstore {
            command = command.arg("(CONDSTORE)");
        }
        let answer = self.exec(&command)?;
        let mut selected = mailbox::parse_select(&answer)?;
        // Without CONDSTORE (Yahoo sends one all the same) the value is not
        // asked of `STATUS`, and changes cannot be followed by it.
        selected.highest_mod_seq = selected.highest_mod_seq.filter(|_| self.features.condstore);
        self.selected = Some(Selected {
            remote: remote.to_owned(),
            uid_validity: selected.uid_validity,
            exists: Some(selected.exists),
            permanent: Self::permanent_of(&answer),
        });
        Ok(selected)
    }

    fn select_qresync(
        &mut self,
        remote: &str,
        known: &QresyncState,
    ) -> Result<QresyncSelect, RemoteError> {
        if !self.features.qresync {
            return Err(protocol("the server does not offer QRESYNC"));
        }
        self.selected = None;
        let command = mailbox::select_qresync_command(remote, known)?;
        let answer = self.exec(&command)?;
        let selected = mailbox::parse_select(&answer)?;
        self.selected = Some(Selected {
            remote: remote.to_owned(),
            uid_validity: selected.uid_validity,
            exists: Some(selected.exists),
            permanent: Self::permanent_of(&answer),
        });
        let (vanished, changed) = mailbox::parse_resync(&answer);
        Ok(QresyncSelect {
            mailbox: selected,
            vanished,
            changed,
        })
    }

    fn enter(&mut self, remote: &str) -> Result<u32, RemoteError> {
        self.check_open()?;
        if let Some(selected) = self
            .selected
            .as_ref()
            .filter(|selected| selected.remote == remote)
        {
            return Ok(selected.uid_validity);
        }
        self.select(remote).map(|mailbox| mailbox.uid_validity)
    }

    fn fetch_newest(&mut self, count: u32) -> Result<Vec<RemoteMessage>, RemoteError> {
        self.check_open()?;
        // A range of as many sequence numbers as the limit, with `*`, may
        // reach past it.
        if self.features.uidonly
            || self
                .message_limit
                .is_some_and(|limit| usize::try_from(count).map_or(true, |count| count >= limit))
        {
            return self.fetch_newest_by_uid(count);
        }
        let exists = self.exists()?;
        if count == 0 || exists == 0 {
            return Ok(Vec::new());
        }
        // Sequence numbers run 1..=exists in uid order; `*` also reaches
        // messages that arrived since the select.
        let first = exists.saturating_sub(count) + 1;
        let command = Command::new("FETCH")
            .arg(&format!("{first}:*"))
            .arg(&message::envelope_items(self.features));
        let answer = self.exchange(&command)?;
        let mut messages = message::envelopes(&answer, Uid::MIN, self.features.utf8_accept);
        if let Some(refused) = refusal(&answer.completion) {
            if !may_blame_a_message(&answer.completion) {
                return Err(self.failed(refused));
            }
            let listed = self.search_range(&(1..=Uid::MAX))?;
            let newest = top_uids(&listed, usize::try_from(count).unwrap_or(usize::MAX));
            self.salvage(&mut messages, &newest, refused)?;
            messages.sort_unstable_by_key(|message| message.uid);
            messages.dedup_by_key(|message| message.uid);
        }
        Ok(messages)
    }

    fn fetch_from(&mut self, from: Uid) -> Result<Vec<RemoteMessage>, RemoteError> {
        let items = message::envelope_items(self.features);
        let fetch = |set: &str| Command::new("UID FETCH").arg(set).arg(&items);
        let answer = self.exchange_paged(
            &fetch(&format!("{from}:*")),
            from,
            |top| fetch(&format!("{from}:{top}")),
            |_| false,
        )?;
        let mut messages = message::envelopes(&answer, from, self.features.utf8_accept);
        if self.over_limit(&answer.completion) {
            // Refused with no word of how far the server got: the messages
            // are listed and asked for in sets within the limit.
            let answered: HashSet<Uid> = messages.iter().map(|message| message.uid).collect();
            let mut rest = self.search_uids(from..=Uid::MAX)?;
            rest.retain(|uid| !answered.contains(uid));
            messages.extend(self.envelopes_of(&rest)?);
        } else if let Some(refused) = refusal(&answer.completion) {
            if !may_blame_a_message(&answer.completion) {
                return Err(self.failed(refused));
            }
            let listed = self.search_uids(from..=Uid::MAX)?;
            self.salvage(&mut messages, &listed, refused)?;
        }
        // A server that works through a limit answers the highest first.
        messages.sort_unstable_by_key(|message| message.uid);
        messages.dedup_by_key(|message| message.uid);
        Ok(messages)
    }

    fn fetch_older(&mut self, before: Uid, count: u32) -> Result<Vec<RemoteMessage>, RemoteError> {
        let Some(top) = before.checked_sub(1).filter(|top| *top >= 1) else {
            return Ok(Vec::new());
        };
        if count == 0 {
            return Ok(Vec::new());
        }
        let ranges = self.search_range(&(1..=top))?;
        let wanted = top_uids(&ranges, usize::try_from(count).unwrap_or(usize::MAX));
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        self.envelopes_of(&wanted)
    }

    fn fetch_uids(&mut self, uids: &[Uid]) -> Result<Vec<RemoteMessage>, RemoteError> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        self.envelopes_of(uids)
    }

    fn fetch_flags(
        &mut self,
        uids: RangeInclusive<Uid>,
        changed_since: Option<u64>,
    ) -> Result<Vec<FlagState>, RemoteError> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        // Gmail's labels are keywords here: they come with the flags.
        let items = match (changed_since, self.features.gmail) {
            (Some(mod_seq), true) => format!("(UID FLAGS X-GM-LABELS) (CHANGEDSINCE {mod_seq})"),
            (Some(mod_seq), false) => format!("(UID FLAGS) (CHANGEDSINCE {mod_seq})"),
            (None, true) => String::from("(UID FLAGS X-GM-LABELS)"),
            (None, false) => String::from("(UID FLAGS)"),
        };
        let fetch = |top: Uid| {
            Command::new("UID FETCH")
                .arg(&format!("{}:{top}", uids.start()))
                .arg(&items)
        };
        let answer = self.exchange_paged(&fetch(*uids.end()), *uids.start(), fetch, |_| false)?;
        if !self.over_limit(&answer.completion) {
            let answer = answer.ok().map_err(|error| self.failed(error))?;
            return Ok(message::flag_states(&answer, &uids));
        }
        // Refused with no word of how far the server got: the messages are
        // listed and asked for in sets within the limit.
        let listed = self.search_uids(uids.clone())?;
        let commands: Vec<Command<'_>> = self
            .sets(&listed)
            .iter()
            .map(|set| Command::new("UID FETCH").arg(set).arg(&items))
            .collect();
        let mut states = Vec::with_capacity(listed.len());
        for answer in self.exec_all(&commands)? {
            states.extend(message::flag_states(&answer, &uids));
        }
        Ok(states)
    }

    fn search_uids(&mut self, uids: RangeInclusive<Uid>) -> Result<Vec<Uid>, RemoteError> {
        // `lo:hi` with `lo` above `hi` means the same as the other way round
        // in IMAP, which an empty range does not.
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        expand(&self.search_range(&uids)?)
    }

    fn search_message_id(&mut self, message_id: &str) -> Result<Vec<Uid>, RemoteError> {
        let Some(value) = quoted_id(message_id) else {
            return Ok(Vec::new());
        };
        let command = Command::new("UID SEARCH")
            .arg("HEADER")
            .arg("Message-ID")
            .arg(&value);
        let answer = self.search_paged(&command, usize::MAX)?;
        expand(&Self::ranges_of(&answer))
    }

    fn search_thread(&mut self, message_ids: &[String]) -> Result<Vec<Uid>, RemoteError> {
        let commands = thread_searches(message_ids);
        if commands.is_empty() {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        for command in &commands {
            // Under a message limit one command searches only the newest.
            let answer = self.search_paged(command, usize::MAX)?;
            found.extend(expand(&Self::ranges_of(&answer))?);
        }
        found.sort_unstable();
        found.dedup();
        if found.is_empty() || !self.features.thread {
            return Ok(found);
        }
        // The server threads the mailbox itself (RFC 5256, REFERENCES): the
        // conversations of the messages found hold the members that no
        // header named, replies that only the subject or an older link
        // tie to them.
        let answer = self.exchange(&Command::new("UID THREAD REFERENCES UTF-8 ALL"))?;
        if let Some(refused) = refusal(&answer.completion) {
            // A server with a message limit cannot thread a mailbox that
            // holds more (RFC 9738): what the headers name stands.
            if self.message_limit.is_some() {
                return Ok(found);
            }
            return Err(self.failed(refused));
        }
        let wanted: HashSet<Uid> = found.iter().copied().collect();
        let mut members = found;
        for line in &answer.untagged {
            if let Some(Response::Thread(groups)) = response::parse(line) {
                for group in groups {
                    if group.iter().any(|uid| wanted.contains(uid)) {
                        members.extend(group);
                    }
                }
            }
        }
        members.sort_unstable();
        members.dedup();
        Ok(members)
    }

    fn search(&mut self, criteria: &SearchCriteria) -> Result<Vec<Uid>, RemoteError> {
        self.search_while(criteria, &|| true)
    }

    fn search_newest(
        &mut self,
        criteria: &SearchCriteria,
        count: u32,
    ) -> Result<Vec<Uid>, RemoteError> {
        self.search_newest_while(criteria, count, &|| true)
    }

    fn search_newest_while(
        &mut self,
        criteria: &SearchCriteria,
        count: u32,
        waiting: &dyn Fn() -> bool,
    ) -> Result<Vec<Uid>, RemoteError> {
        if count == 0 || !waiting() {
            return Ok(Vec::new());
        }
        let wanted = usize::try_from(count).unwrap_or(usize::MAX);
        // A filter the server cannot apply runs on the whole answer:
        // cutting the hits first would leave it too few.
        // Under a message limit the server may cut the window, or refuse to
        // sort: the whole search is paged instead.
        let cuttable = self.message_limit.is_none()
            && (self.features.gmail || criteria.has_attachments.is_none());
        if cuttable && self.features.partial && self.features.esearch {
            let search = search::command(criteria, self.features, Return::Newest(count))?;
            let answer = self.exec(&search.command)?;
            return Self::window_of(&answer);
        }
        if cuttable && self.features.sort {
            if self.features.esort && self.features.context_sort {
                // The server cuts the window itself (RFC 5267): only the
                // `count` newest by date come back.
                let search = search::command(criteria, self.features, Return::NewestByDate(count))?;
                let answer = self.exec(&search.command)?;
                return Self::window_of(&answer);
            }
            let search = search::command(criteria, self.features, Return::ByDate)?;
            let answer = self.exec(&search.command)?;
            let mut newest = Self::sorted_uids(&answer);
            newest.truncate(wanted);
            newest.sort_unstable();
            return Ok(newest);
        }
        let found = self.search_while(criteria, waiting)?;
        Ok(found
            .get(found.len().saturating_sub(wanted)..)
            .unwrap_or_default()
            .to_vec())
    }

    fn search_fetch(
        &mut self,
        criteria: &SearchCriteria,
        count: u32,
    ) -> Result<Option<Vec<RemoteMessage>>, RemoteError> {
        let chainable = self.message_limit.is_none()
            && self.features.searchres
            && self.features.partial
            && self.features.esearch
            && (self.features.gmail || criteria.has_attachments.is_none());
        if !chainable {
            return Ok(None);
        }
        if count == 0 {
            return Ok(Some(Vec::new()));
        }
        let search = search::command(criteria, self.features, Return::SaveNewest(count))?;
        let fetch = Command::new("UID FETCH")
            .arg("$")
            .arg(&message::envelope_items(self.features));
        // The server runs them in order: `$` is the window the search kept.
        let answers = self.exec_all(&[search.command, fetch])?;
        let mut messages = answers
            .last()
            .map(|answer| message::envelopes(answer, Uid::MIN, self.features.utf8_accept))
            .unwrap_or_default();
        messages.sort_unstable_by_key(|message| message.uid);
        Ok(Some(messages))
    }

    fn fetch_raw(&mut self, uid: Uid) -> Result<Option<Vec<u8>>, RemoteError> {
        let command = Command::new("UID FETCH")
            .arg(&uid.to_string())
            .arg("BODY.PEEK[]");
        let answer = self.exec(&command)?;
        Ok(message::raw(answer, uid))
    }

    fn fetch_structure(&mut self, uid: Uid) -> Result<Option<BodyPart>, RemoteError> {
        let command = Command::new("UID FETCH")
            .arg(&uid.to_string())
            .arg("BODYSTRUCTURE");
        let answer = self.exec(&command)?;
        Ok(message::structure(&answer, uid))
    }

    fn fetch_structures(&mut self, uids: &[Uid]) -> Result<Vec<(Uid, BodyPart)>, RemoteError> {
        let commands: Vec<Command<'_>> = self
            .sets(uids)
            .iter()
            .map(|set| Command::new("UID FETCH").arg(set).arg("BODYSTRUCTURE"))
            .collect();
        let mut found = Vec::with_capacity(uids.len());
        for answer in self.exec_all(&commands)? {
            found.extend(message::structures(&answer));
        }
        Ok(found)
    }

    fn fetch_sections(
        &mut self,
        uid: Uid,
        parts: &[&BodyPart],
    ) -> Result<Vec<Option<Vec<u8>>>, RemoteError> {
        if parts.is_empty() {
            return Ok(Vec::new());
        }
        if self.features.binary
            && let Some(contents) = self.sections(uid, parts, true)?
        {
            return Ok(contents);
        }
        self.sections(uid, parts, false)?
            .ok_or_else(|| protocol("the server refused a part it was asked for as stored"))
    }

    fn fetch_section_range(
        &mut self,
        uid: Uid,
        part: &BodyPart,
        offset: u64,
        length: u64,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        if length == 0 {
            return Ok(Some(Vec::new()));
        }
        let by_server = self.features.binary && server_decodes(part);
        let identity = matches!(
            part.encoding,
            PartEncoding::SevenBit
                | PartEncoding::EightBit
                | PartEncoding::Binary
                | PartEncoding::Other
        );
        if by_server || identity {
            let item = if by_server {
                "BINARY.PEEK"
            } else {
                "BODY.PEEK"
            };
            let command = Command::new("UID FETCH")
                .arg(&uid.to_string())
                .arg(&format!("({item}[{}]<{offset}.{length}>)", part.section));
            let answer = self.exchange(&command)?;
            // A part the server cannot decode (RFC 3516): read it whole below.
            let unknown = by_server
                && matches!(
                    &answer.completion.code,
                    Some(Code::Other(name)) if name == "UNKNOWN-CTE"
                );
            if !unknown {
                let answer = answer.ok().map_err(|error| self.failed(error))?;
                return Ok(Self::ranged(&answer, uid, &part.section, by_server));
            }
        }
        // Content in a transfer encoding the server does not undo cannot be
        // cut where the decoded content is: read the part, decode it, cut.
        let whole = self
            .sections(uid, &[part], false)?
            .ok_or_else(|| protocol("the server refused a part it was asked for as stored"))?
            .into_iter()
            .next()
            .flatten();
        Ok(whole.map(|data| fluxmail_engine::cut(data, offset, length)))
    }

    fn store_flags(&mut self, updates: &[FlagUpdate]) -> Result<FlagsLeft, RemoteError> {
        let mut left = FlagsLeft::default();
        // Gmail keeps its labels apart from the flags: they are written with
        // `X-GM-LABELS`, and the rest goes as flags.
        let plain: Vec<FlagUpdate>;
        let updates = if self.features.gmail {
            left.failed = self.store_labels(updates)?;
            plain = updates
                .iter()
                .map(|update| {
                    let mut update = update.clone();
                    update.add_keywords.retain(|name| !is_label(name));
                    update.remove_keywords.retain(|name| !is_label(name));
                    update
                })
                .collect();
            &plain[..]
        } else {
            updates
        };
        for batch in store::batches(updates)? {
            // A keyword the mailbox cannot keep is left out instead of
            // failing the whole `STORE`.
            let add = self.storable(&batch.add);
            if add.is_empty() && batch.remove.is_empty() {
                continue;
            }
            match self.store_batch(&batch, &add) {
                Ok(changed) => left.changed.extend(changed),
                Err(error) if self.spares_others(&error) => {
                    left.failed.push((batch.uids, error));
                }
                Err(error) => return Err(error),
            }
        }
        left.changed.sort_unstable();
        left.changed.dedup();
        Ok(left)
    }

    fn set_quota(&mut self, root: &str, limits: &[QuotaLimit]) -> Result<(), RemoteError> {
        if !self.features.quota {
            return Err(protocol("the server does not offer QUOTA"));
        }
        let mut resources: Vec<String> = limits
            .iter()
            .map(|limit| {
                let (name, unit) = quota_resource_name(limit.resource);
                format!("{name} {}", limit.limit.div_ceil(unit))
            })
            .collect();
        // `SETQUOTA` replaces every limit of the root: the ones the caller
        // cannot name go along unchanged.
        for other in self.other_limits(root)? {
            resources.push(format!("{} {}", other.resource, other.limit));
        }
        // The server's own words come back when it refuses (a missing
        // permission is `Denied`).
        let command = Command::new("SETQUOTA")
            .mailbox(root)?
            .arg(&format!("({})", resources.join(" ")));
        self.exec(&command).map(drop)
    }

    fn search_mailboxes(
        &mut self,
        remotes: &[String],
        criteria: &SearchCriteria,
        count: u32,
    ) -> Result<Option<Vec<MailboxHits>>, RemoteError> {
        if !self.features.multisearch || !self.features.esearch || remotes.is_empty() {
            return Ok(None);
        }
        let search = search::command_in(criteria, self.features, remotes)?;
        if search.attachments.is_some() {
            // A filter the server cannot apply runs on each mailbox's hits.
            return Ok(None);
        }
        let answer = self.exec(&search.command)?;
        let keep = usize::try_from(count).unwrap_or(usize::MAX);
        let mut hits = Vec::new();
        for line in &answer.untagged {
            let Some(Response::Esearch(data)) = response::parse(line) else {
                continue;
            };
            let (Some(name), Some(uid_validity)) = (data.mailbox, data.uid_validity) else {
                continue;
            };
            let Some(remote) = remotes
                .iter()
                .find(|remote| mailbox::key(remote) == mailbox::key(&name))
                .cloned()
            else {
                continue;
            };
            let mut uids = expand(&data.all)?;
            uids.drain(..uids.len().saturating_sub(keep));
            if !uids.is_empty() {
                hits.push(MailboxHits {
                    remote,
                    uid_validity,
                    uids,
                });
            }
        }
        Ok(Some(hits))
    }

    fn mark_seen(&mut self, uids: RangeInclusive<Uid>) -> Result<(), RemoteError> {
        if uids.is_empty() {
            return Ok(());
        }
        // A range that may hold more messages than the server's limit would
        // be stored in part only: those it holds are named in sets then.
        let span = usize::try_from(uids.end() - uids.start()).unwrap_or(usize::MAX);
        let sets = if self.message_limit.is_some_and(|limit| span >= limit) {
            let listed = self.search_uids(uids)?;
            self.sets(&listed)
        } else {
            vec![format!("{}:{}", uids.start(), uids.end())]
        };
        let commands: Vec<Command<'_>> = sets
            .iter()
            .map(|set| {
                Command::new("UID STORE")
                    .arg(set)
                    .arg("+FLAGS.SILENT (\\Seen)")
            })
            .collect();
        self.exec_all(&commands).map(drop)
    }

    fn move_messages(&mut self, uids: &[Uid], to: &str) -> Result<Option<CopyUid>, RemoteError> {
        if uids.is_empty() {
            return Ok(None);
        }
        let command = if self.features.uid_move {
            "UID MOVE"
        } else {
            // Refuse before copying if the source cannot be removed by UID.
            self.ensure_exact_expunge(uids)?;
            "UID COPY"
        };
        let sets = self.sets(uids);
        let moved = self.transfer_uids(command, &sets, uids.len(), to)?;
        if !self.features.uid_move {
            // Nothing is deleted unless all copies worked.
            self.delete_marked(&sets)?;
        }
        Ok(moved)
    }

    fn copy_messages(&mut self, uids: &[Uid], to: &str) -> Result<Option<CopyUid>, RemoteError> {
        let sets = self.sets(uids);
        self.transfer_uids("UID COPY", &sets, uids.len(), to)
    }

    fn expunge(&mut self, uids: &[Uid]) -> Result<(), RemoteError> {
        if uids.is_empty() {
            return Ok(());
        }
        self.ensure_exact_expunge(uids)?;
        let sets = self.sets(uids);
        self.delete_marked(&sets)
    }

    fn append(
        &mut self,
        remote: &str,
        raw: &[u8],
        flags: MessageFlags,
        keywords: &[String],
        internal_date: Option<i64>,
    ) -> Result<Option<(u32, Uid)>, RemoteError> {
        let message = AppendMessage {
            raw,
            flags,
            keywords,
            internal_date,
        };
        self.check_append_limit(remote, &[message])?;
        let command = self.append_command(Command::new("APPEND").mailbox(remote)?, &[message])?;
        let answer = self.exec_or_create(&command, remote)?;
        Ok(Self::appended(&answer, 1).pop().flatten())
    }

    fn append_catenated(
        &mut self,
        remote: &str,
        parts: &[CatenatePart<'_>],
        flags: MessageFlags,
        keywords: &[String],
        internal_date: Option<i64>,
    ) -> Result<Option<(u32, Uid)>, RemoteError> {
        if !self.features.catenate {
            return Err(unsupported("the server does not offer CATENATE"));
        }
        if parts.is_empty() {
            return Err(protocol("a CATENATE message needs at least one part"));
        }
        let command = Command::new("APPEND").mailbox(remote)?;
        let command = self.append_attributes(command, flags, keywords, internal_date)?;
        let command = self.catenate_command(command, parts)?;
        let answer = self.exec_or_create(&command, remote)?;
        Ok(Self::appended(&answer, 1).pop().flatten())
    }

    fn authorize_urls(
        &mut self,
        urls: &[(MessageUrl<'_>, UrlAccess)],
    ) -> Result<Vec<String>, RemoteError> {
        if !self.features.urlauth {
            return Err(unsupported("the server does not offer URLAUTH"));
        }
        let Some(origin) = &self.origin else {
            return Err(unsupported(
                "the session does not know the account's user name, which the URLs of URLAUTH name",
            ));
        };
        if urls.is_empty() {
            return Ok(Vec::new());
        }
        let utf8 = self.utf8_mailboxes();
        let mut command = Command::new("GENURLAUTH");
        for (at, access) in urls {
            command = command
                .string(url::rump(origin, at, *access, utf8)?, false)?
                .arg("INTERNAL");
        }
        let answer = self.exec(&command)?;
        let authorized = answer
            .untagged
            .iter()
            .find_map(|line| match response::parse(line) {
                Some(Response::GenUrlAuth(authorized)) => Some(authorized),
                _ => None,
            })
            .unwrap_or_default();
        if authorized.len() != urls.len() {
            return Err(protocol(format!(
                "the server authorized {} of {} URLs",
                authorized.len(),
                urls.len()
            )));
        }
        Ok(authorized)
    }

    fn fetch_url(&mut self, url: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        if !self.features.urlauth {
            return Err(unsupported("the server does not offer URLAUTH"));
        }
        let answer = self.exec(&Command::new("URLFETCH").string(url, false)?)?;
        answer
            .untagged
            .iter()
            .find_map(|line| match response::parse(line) {
                Some(Response::UrlFetch { data }) => Some(data.map(std::borrow::Cow::into_owned)),
                _ => None,
            })
            .ok_or_else(|| protocol("the server answered URLFETCH without data"))
    }

    fn reset_url_key(&mut self, remote: Option<&str>) -> Result<(), RemoteError> {
        if !self.features.urlauth {
            return Err(unsupported("the server does not offer URLAUTH"));
        }
        let command = match remote {
            Some(name) => Command::new("RESETKEY").mailbox(name)?,
            None => Command::new("RESETKEY"),
        };
        self.exec(&command).map(drop)
    }

    fn append_limit(&mut self, remote: &str) -> Result<Option<u64>, RemoteError> {
        if self.features.max_upload.is_some() || !self.append_limit_per_mailbox {
            return Ok(self.features.max_upload);
        }
        if let Some(limit) = self.append_limits.get(remote) {
            return Ok(*limit);
        }
        // A refusal (the mailbox is not there yet) is not the limit's
        // answer: the `APPEND` itself will say what is wrong.
        let command = Command::new("STATUS").mailbox(remote)?.arg("(APPENDLIMIT)");
        let answer = self.exchange(&command)?;
        if answer.completion.status != Status::Ok {
            return Ok(None);
        }
        let limit = answer
            .untagged
            .iter()
            .find_map(|line| match response::parse(line) {
                Some(Response::Status(data)) => data.get("APPENDLIMIT"),
                _ => None,
            });
        self.append_limits.insert(remote.to_owned(), limit);
        Ok(limit)
    }

    fn append_many(
        &mut self,
        remote: &str,
        messages: &[AppendMessage<'_>],
    ) -> Result<Appended, RemoteError> {
        if self.features.multiappend && messages.len() > 1 {
            // One command: the server stores all of them or none.
            return Ok(match self.append_together(remote, messages) {
                Ok(answer) => Appended {
                    stored: Self::appended(&answer, messages.len()),
                    failure: None,
                },
                Err(failure) => Appended {
                    stored: Vec::new(),
                    failure: Some(failure),
                },
            });
        }
        let mut stored = Vec::with_capacity(messages.len());
        for message in messages {
            match self.append(
                remote,
                message.raw,
                message.flags,
                message.keywords,
                message.internal_date,
            ) {
                Ok(uid) => stored.push(uid),
                Err(failure) => {
                    return Ok(Appended {
                        stored,
                        failure: Some(failure),
                    });
                }
            }
        }
        Ok(Appended {
            stored,
            failure: None,
        })
    }

    fn replace(
        &mut self,
        uid: Uid,
        remote: &str,
        message: &AppendMessage<'_>,
    ) -> Result<Option<(u32, Uid)>, RemoteError> {
        if !self.features.replace {
            return Err(RemoteError::new(
                RemoteErrorKind::Unsupported,
                "the server does not offer REPLACE",
            ));
        }
        self.check_append_limit(remote, &[*message])?;
        let command = Command::new("UID REPLACE")
            .arg(&uid.to_string())
            .mailbox(remote)?;
        let command = self.append_command(command, &[*message])?;
        let answer = self.exec(&command)?;
        Ok(Self::appended(&answer, 1).pop().flatten())
    }

    fn create(&mut self, name: &str) -> Result<String, RemoteError> {
        let remote = self.server_name(name);
        self.exec(&Command::new("CREATE").mailbox(&remote)?)?;
        Ok(remote)
    }

    fn rename(&mut self, remote: &str, name: &str) -> Result<String, RemoteError> {
        let renamed = self.server_name(name);
        self.leave_selection(remote)?;
        self.exec(&Command::new("RENAME").mailbox(remote)?.mailbox(&renamed)?)?;
        Ok(renamed)
    }

    fn delete(&mut self, remote: &str) -> Result<(), RemoteError> {
        self.leave_selection(remote)?;
        self.exec(&Command::new("DELETE").mailbox(remote)?)?;
        Ok(())
    }

    fn subscribe(&mut self, remote: &str) -> Result<(), RemoteError> {
        self.exec(&Command::new("SUBSCRIBE").mailbox(remote)?)
            .map(drop)
    }

    fn unsubscribe(&mut self, remote: &str) -> Result<(), RemoteError> {
        self.exec(&Command::new("UNSUBSCRIBE").mailbox(remote)?)
            .map(drop)
    }

    fn quota_roots(&mut self, remote: &str) -> Result<Vec<QuotaRoot>, RemoteError> {
        if !self.features.quota {
            return Err(protocol("the server does not offer QUOTA"));
        }
        let answer = self.exec(&Command::new("GETQUOTAROOT").mailbox(remote)?)?;
        let mut found = QuotaAnswers::default();
        found.add(&answer);
        // A server may name a root of the mailbox without reporting it.
        for root in found.unreported() {
            if let Some(answer) = self.quota_of_root(&root)? {
                found.add(&answer);
            }
        }
        // The account's own quota is the root with the empty name, which
        // the roots of a mailbox do not always include.
        if !found.reported.iter().any(|root| root.root.is_empty())
            && let Some(answer) = self.quota_of_root("")?
        {
            found.add(&answer);
        }
        Ok(found.reported)
    }

    fn notify(&mut self, selected: Option<&str>, others: &[String]) -> Result<(), RemoteError> {
        if !self.features.notify {
            return Err(protocol("the server does not offer NOTIFY"));
        }
        let mut groups = Vec::new();
        if let Some(remote) = selected {
            self.enter(remote)?;
            groups.push(String::from(
                "(selected (MessageNew (UID FLAGS) MessageExpunge FlagChange))",
            ));
        }
        if !others.is_empty() {
            let names = others
                .iter()
                .map(|name| command::quote(name))
                .collect::<Result<Vec<_>, _>>()?;
            groups.push(format!(
                "(mailboxes ({}) (MessageNew MessageExpunge FlagChange))",
                names.join(" ")
            ));
        }
        // The folder tree too (RFC 5465 5.3, 5.4): made, deleted, renamed,
        // subscribed, unsubscribed.
        let mut with_folders = groups.clone();
        with_folders.push(String::from("(personal (MailboxName SubscriptionChange))"));
        let answer = self.exchange(&Command::new("NOTIFY SET").arg(&with_folders.join(" ")))?;
        // A server that lacks an event refuses the whole request with
        // `BADEVENT`: ask again for what it has.
        let events_lacking = matches!(
            &answer.completion.code,
            Some(Code::Other(name)) if name == "BADEVENT"
        );
        if events_lacking {
            let command = if groups.is_empty() {
                Command::new("NOTIFY NONE")
            } else {
                Command::new("NOTIFY SET").arg(&groups.join(" "))
            };
            self.exec(&command)?;
            self.notify = !groups.is_empty();
        } else {
            answer.ok().map_err(|error| self.failed(error))?;
            self.notify = true;
        }
        self.changed.clear();
        self.folders_changed = false;
        Ok(())
    }

    fn wait_changes(&mut self, timeout: Duration) -> Result<Notified, RemoteError> {
        self.check_open()?;
        if !self.notify {
            return Err(protocol("NOTIFY is not set"));
        }
        if !self.changed.is_empty() || self.folders_changed {
            return Ok(self.take_notified());
        }
        let timeout = timeout.clamp(MIN_IDLE, MAX_IDLE);
        self.client
            .begin_wait(timeout)
            .map_err(|e| self.failed(e))?;
        let outcome = self.collect_changes();
        let ended = self.client.end_wait();
        outcome.and(ended).map_err(|error| self.failed(error))?;
        Ok(self.take_notified())
    }

    fn idle(&mut self, timeout: Duration) -> Result<IdleOutcome, RemoteError> {
        self.check_open()?;
        if !self.features.idle {
            return Err(protocol("the server does not offer IDLE"));
        }
        if self.selected.is_none() {
            return Err(protocol("no mailbox is selected"));
        }
        let timeout = timeout.clamp(MIN_IDLE, MAX_IDLE);
        let start = self.client.idle_start().map_err(|e| self.failed(e))?;
        let (tag, mut untagged) = match start {
            IdleStart::Waiting { tag, untagged } => (tag, untagged),
            IdleStart::Refused(answer) => {
                self.selected = None;
                return Err(protocol(format!(
                    "the server refused IDLE: {}",
                    answer.completion.text
                )));
            }
        };

        // What came ahead of the go-ahead is news as well, and the server
        // will not repeat it. Only a count that is known already is none.
        let known = self.selected.as_ref().and_then(|selected| selected.exists);
        let mut changed = untagged.iter().any(|line| match response::parse(line) {
            Some(Response::Exists(count)) => known != Some(count),
            Some(answer) => is_change(&answer),
            None => false,
        });
        let mut hung_up = false;
        // The wire enforces `timeout` across servers' keepalive lines.
        self.client
            .begin_wait(timeout)
            .map_err(|e| self.failed(e))?;
        let waited = loop {
            if changed || hung_up {
                break Ok(());
            }
            match self.client.read_until_deadline() {
                Ok(Some(line)) => {
                    match response::parse(&line) {
                        Some(Response::State(completion)) if completion.status == Status::Bye => {
                            hung_up = true;
                        }
                        Some(answer) => changed = is_change(&answer),
                        None => {}
                    }
                    untagged.push(line);
                }
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
            }
        };
        let ended = self.client.end_wait();
        waited.and(ended).map_err(|error| self.failed(error))?;
        if hung_up {
            self.selected = None;
            return Err(no_connection("the connection ended while waiting for mail"));
        }

        // `DONE`, then the tagged answer, so the next command starts on a
        // clean connection; what arrives meanwhile counts as news too.
        let answer = self
            .client
            .idle_stop(&tag, untagged)
            .map_err(|error| self.failed(error))?;
        self.track(&answer.untagged, &Command::new("IDLE"));
        changed |= answer.untagged.iter().any(|line| {
            matches!(
                response::numeric(line),
                Some((_, word)) if word.eq_ignore_ascii_case(b"EXISTS")
                    || word.eq_ignore_ascii_case(b"EXPUNGE")
            ) || (line
                .get(2)
                .is_some_and(|byte| byte.eq_ignore_ascii_case(&b'V'))
                && matches!(
                    response::parse(line),
                    Some(Response::Vanished { earlier: false, .. })
                ))
        });
        if changed {
            Ok(IdleOutcome::Changed)
        } else {
            Ok(IdleOutcome::TimedOut)
        }
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        let link: Arc<dyn Interrupt> = Arc::<Link>::clone(&self.link);
        Some(link)
    }

    fn logout(&mut self) {
        // A link that already failed has nothing to say goodbye to: LOGOUT
        // would only wait out another read timeout.
        if !self.link.interrupted() && !self.link.failed() {
            drop(self.client.command(&Command::new("LOGOUT")));
        }
    }

    fn take_alerts(&mut self) -> Vec<String> {
        self.client.take_alerts()
    }

    fn create_special(&mut self, name: &str, role: MailboxRole) -> Result<String, RemoteError> {
        let remote = self.server_name(name);
        let attribute = match role {
            MailboxRole::Sent => Some("\\Sent"),
            MailboxRole::Drafts => Some("\\Drafts"),
            MailboxRole::Trash => Some("\\Trash"),
            MailboxRole::Junk => Some("\\Junk"),
            MailboxRole::Archive => Some("\\Archive"),
            MailboxRole::Inbox
            | MailboxRole::All
            | MailboxRole::Important
            | MailboxRole::Flagged
            | MailboxRole::Snoozed
            | MailboxRole::Scheduled
            | MailboxRole::Memos
            | MailboxRole::Other => None,
        };
        let mut command = Command::new("CREATE").mailbox(&remote)?;
        if let Some(attribute) = attribute
            && self.features.create_special_use
        {
            command = command.arg(&format!("(USE ({attribute}))"));
        }
        self.exec(&command)?;
        Ok(remote)
    }

    fn set_mailbox_color(
        &mut self,
        remote: &str,
        color: Option<&MailboxColor>,
    ) -> Result<(), RemoteError> {
        if !self.features.metadata {
            return Err(RemoteError::new(
                RemoteErrorKind::Unsupported,
                "the server does not offer METADATA, so it cannot keep mailbox colors",
            ));
        }
        let command = Command::new("SETMETADATA").mailbox(remote)?;
        let command = match color {
            Some(color) => command
                .arg(&format!("({COLOR_ENTRY}"))
                .string(format!("{},{}", color.text, color.background), false)?
                .raw(")"),
            None => command.arg(&format!("({COLOR_ENTRY} NIL)")),
        };
        self.exec(&command).map(drop)
    }

    fn acl(&mut self, remote: &str) -> Result<Vec<AclEntry>, RemoteError> {
        self.require_acl()?;
        let answer = self.exec(&Command::new("GETACL").mailbox(remote)?)?;
        Ok(answer
            .untagged
            .iter()
            .filter_map(|line| match response::parse(line) {
                Some(Response::Acl { entries, .. }) => Some(entries),
                _ => None,
            })
            .flatten()
            .map(|(identifier, rights)| AclEntry {
                identifier,
                rights: self.rights_from_server(rights),
                others: Vec::new(),
            })
            .collect())
    }

    fn list_rights(&mut self, remote: &str, identifier: &str) -> Result<AclRights, RemoteError> {
        self.require_acl()?;
        let command = Command::new("LISTRIGHTS")
            .mailbox(remote)?
            .string(identifier, self.utf8_mailboxes())?;
        let answer = self.exec(&command)?;
        answer
            .untagged
            .iter()
            .find_map(|line| match response::parse(line) {
                Some(Response::ListRights {
                    required, optional, ..
                }) => Some(AclRights {
                    required: self.rights_from_server(required),
                    optional: optional
                        .into_iter()
                        .map(|group| self.rights_from_server(group))
                        .collect(),
                }),
                _ => None,
            })
            .ok_or_else(|| protocol("the server sent no LISTRIGHTS answer"))
    }

    fn set_acl(&mut self, remote: &str, identifier: &str, rights: &str) -> Result<(), RemoteError> {
        self.require_acl()?;
        let command = Command::new("SETACL")
            .mailbox(remote)?
            .string(identifier, self.utf8_mailboxes())?
            .string(self.rights_for_server(rights), false)?;
        self.exec(&command).map(drop)
    }

    fn delete_acl(&mut self, remote: &str, identifier: &str) -> Result<(), RemoteError> {
        self.require_acl()?;
        let command = Command::new("DELETEACL")
            .mailbox(remote)?
            .string(identifier, self.utf8_mailboxes())?;
        self.exec(&command).map(drop)
    }
}

impl ImapSession {
    /// Leaves the selected mailbox when it is `remote`, without expunging
    /// anything: with UNSELECT (RFC 3691) the server lets go of it, which a
    /// mailbox about to be renamed or deleted needs. A server without the
    /// extension keeps it selected until the next `SELECT`; the session
    /// forgets it in both cases.
    fn leave_selection(&mut self, remote: &str) -> Result<(), RemoteError> {
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| selected.remote == remote)
        {
            if self.features.unselect {
                self.exec(&Command::new("UNSELECT"))?;
            }
            self.selected = None;
        }
        Ok(())
    }

    /// Refuses, before sending anything, a message over the limit the
    /// server states for mailbox `remote` (APPENDLIMIT, RFC 7889).
    fn check_append_limit(
        &mut self,
        remote: &str,
        messages: &[AppendMessage<'_>],
    ) -> Result<(), RemoteError> {
        let Some(limit) = self.append_limit(remote)? else {
            return Ok(());
        };
        let too_big = messages
            .iter()
            .map(|message| u64::try_from(message.raw.len()).unwrap_or(u64::MAX))
            .find(|size| *size > limit);
        match too_big {
            Some(size) => Err(protocol(format!(
                "the message is {size} bytes, more than the {limit} bytes the server takes"
            ))),
            None => Ok(()),
        }
    }

    /// `command` followed by each of `messages` as `APPEND` data: flags,
    /// date and the literal (RFC 3501; several messages in one command are
    /// MULTIAPPEND, RFC 3502).
    fn append_command<'c>(
        &self,
        mut command: Command<'c>,
        messages: &[AppendMessage<'c>],
    ) -> Result<Command<'c>, RemoteError> {
        for message in messages {
            command = self.append_attributes(
                command,
                message.flags,
                message.keywords,
                message.internal_date,
            )?;
            command = if self.features.utf8_accept && header_is_utf8(message.raw) {
                command.arg("UTF8 (").literal(message.raw, true).raw(")")
            } else {
                command.raw(" ").literal(message.raw, false)
            };
        }
        Ok(command)
    }

    /// The flags and the date that precede the data of one message in an
    /// `APPEND`.
    fn append_attributes<'c>(
        &self,
        mut command: Command<'c>,
        flags: MessageFlags,
        keywords: &[String],
        internal_date: Option<i64>,
    ) -> Result<Command<'c>, RemoteError> {
        let update = FlagUpdate {
            seen: flags.seen.then_some(true),
            flagged: flags.flagged.then_some(true),
            answered: flags.answered.then_some(true),
            draft: flags.draft.then_some(true),
            forwarded: flags.forwarded.then_some(true),
            add_keywords: keywords.to_vec(),
            ..FlagUpdate::default()
        };
        let planned = store::batches(&[update])?;
        let names = planned
            .first()
            .map(|batch| batch.add.join(" "))
            .unwrap_or_default();
        if !names.is_empty() {
            command = command.arg(&format!("({names})"));
        }
        if let Some(date) = internal_date {
            command = command.arg(&format!("\"{}\"", datetime::format(date)));
        }
        Ok(command)
    }

    /// `command` followed by the `CATENATE` data of one message (RFC 4469):
    /// the texts as literals and the URLs of the sections the server holds.
    fn catenate_command<'c>(
        &self,
        command: Command<'c>,
        parts: &[CatenatePart<'c>],
    ) -> Result<Command<'c>, RemoteError> {
        let utf8 = self.utf8_mailboxes();
        let mut command = command.arg("CATENATE (");
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                command = command.raw(" ");
            }
            command = match part {
                CatenatePart::Text(bytes) => command.raw("TEXT ").literal(bytes, false),
                CatenatePart::Url(at) => command.raw("URL").string(url::path(at, utf8)?, false)?,
            };
        }
        Ok(command.raw(")"))
    }

    /// Sends `messages` in one `APPEND` (MULTIAPPEND).
    fn append_together(
        &mut self,
        remote: &str,
        messages: &[AppendMessage<'_>],
    ) -> Result<Answer, RemoteError> {
        self.check_append_limit(remote, messages)?;
        let command = self.append_command(Command::new("APPEND").mailbox(remote)?, messages)?;
        self.exec_or_create(&command, remote)
    }

    /// For each of `count` messages an `APPEND` stored, its `(UIDVALIDITY,
    /// uid)` when the answer's `APPENDUID` names one uid for each.
    fn appended(answer: &Answer, count: usize) -> Vec<Option<(u32, Uid)>> {
        let Some(Code::AppendUid { uid_validity, uids }) = &answer.completion.code else {
            return vec![None; count];
        };
        // A set can name far more uids than there were messages.
        let named: Vec<Uid> = uids
            .iter()
            .flat_map(|range| range.clone())
            .take(count.saturating_add(1))
            .collect();
        if named.len() != count {
            return vec![None; count];
        }
        named
            .into_iter()
            .map(|uid| Some((*uid_validity, uid)))
            .collect()
    }

    /// The answer to `GETQUOTA root`; `None` when the server refuses it
    /// (the root is not there, or not the account's to ask about).
    fn quota_of_root(&mut self, root: &str) -> Result<Option<Answer>, RemoteError> {
        let answer = self.exchange(&Command::new("GETQUOTA").mailbox(root)?)?;
        Ok((answer.completion.status == Status::Ok).then_some(answer))
    }

    /// The limits of quota root `root` on resources [`QuotaResource`] does
    /// not name. Fails when the server does not tell them, or names one that
    /// cannot be sent back.
    fn other_limits(&mut self, root: &str) -> Result<Vec<OtherQuota>, RemoteError> {
        let mut found = QuotaAnswers::default();
        if let Some(answer) = self.quota_of_root(root)? {
            found.add(&answer);
        }
        if found.reported.is_empty() {
            return Err(protocol(
                "the server does not tell which limits are set now, so none was changed",
            ));
        }
        let others: Vec<OtherQuota> = found
            .reported
            .into_iter()
            .flat_map(|root| root.others)
            .collect();
        match others.iter().find(|other| !is_atom(&other.resource)) {
            Some(other) => Err(protocol(format!(
                "the server limits {:?}, which cannot be kept, so no limit was changed",
                other.resource
            ))),
            None => Ok(others),
        }
    }

    /// Reads what the server pushes until something worth reporting came
    /// in, the wait ran out, or the connection ended. Reports everything
    /// that is already read, so a burst is one answer.
    fn collect_changes(&mut self) -> Result<(), RemoteError> {
        loop {
            let Some(line) = self.client.read_until_deadline()? else {
                return Ok(());
            };
            self.push_news(&line)?;
            if self.changed.is_empty() && !self.folders_changed {
                continue;
            }
            while self.client.has_buffered() {
                let line = self.client.read()?;
                self.push_news(&line)?;
            }
            return Ok(());
        }
    }

    /// Notes what one pushed answer says changed.
    fn push_news(&mut self, line: &[u8]) -> Result<(), RemoteError> {
        if let Some(remote) = mailbox::status_mailbox(line) {
            self.report(mailbox::key(&remote).to_owned());
            return Ok(());
        }
        match response::parse(line) {
            Some(Response::State(completion)) if completion.status == Status::Bye => {
                self.selected = None;
                Err(no_connection("the connection ended while waiting for mail"))
            }
            // A mailbox listed unasked: `MailboxName` or `SubscriptionChange`.
            Some(Response::List(_)) => {
                self.report_folders();
                Ok(())
            }
            Some(
                Response::Exists(_)
                | Response::Expunge
                | Response::Fetch(_)
                | Response::Vanished { earlier: false, .. },
            ) => {
                if let Some(selected) = &mut self.selected {
                    match response::numeric(line) {
                        Some((count, word)) if word.eq_ignore_ascii_case(b"EXISTS") => {
                            selected.exists = Some(count);
                        }
                        Some((_, word)) if word.eq_ignore_ascii_case(b"EXPUNGE") => {
                            selected.exists = selected.exists.map(|count| count.saturating_sub(1));
                        }
                        _ => {}
                    }
                }
                self.report_selected(true);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// `fetch_newest` for a session that must not send message numbers
    /// (UIDONLY): the newest `count` messages are those with the highest
    /// uids, which a search names.
    fn fetch_newest_by_uid(&mut self, count: u32) -> Result<Vec<RemoteMessage>, RemoteError> {
        if self.selected.is_none() {
            return Err(protocol("no mailbox is selected"));
        }
        if count == 0 {
            return Ok(Vec::new());
        }
        let criteria = SearchCriteria::default();
        let wanted = usize::try_from(count).unwrap_or(usize::MAX);
        let cut_by_server = self.features.esearch
            && self.features.partial
            && self.message_limit.is_none_or(|limit| wanted < limit);
        let uids = if cut_by_server {
            // The server cuts the window itself (RFC 9394).
            let search = search::command(&criteria, self.features, Return::Newest(count))?;
            let answer = self.exec(&search.command)?;
            Self::window_of(&answer)?
        } else {
            let search = search::command(&criteria, self.features, Return::All)?;
            let answer = self.search_paged(&search.command, wanted)?;
            top_uids(&Self::ranges_of(&answer), wanted)
        };
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        self.envelopes_of(&uids)
    }

    /// The uids of the window an `ESEARCH ... PARTIAL` answer holds,
    /// ascending.
    fn window_of(answer: &Answer) -> Result<Vec<Uid>, RemoteError> {
        let mut uids = Vec::new();
        for line in &answer.untagged {
            if let Some(Response::Esearch(data)) = response::parse(line)
                && let Some(window) = data.partial
            {
                uids.extend(expand(&window)?);
            }
        }
        uids.sort_unstable();
        uids.dedup();
        Ok(uids)
    }

    /// The numbers of a `SORT` answer, in the order the server sorted them.
    fn sorted_uids(answer: &Answer) -> Vec<Uid> {
        answer
            .untagged
            .iter()
            .filter_map(|line| match response::parse(line) {
                Some(Response::Sort(numbers)) => Some(numbers),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// The bytes a ranged `FETCH` of `section` returned for `uid`: empty
    /// when the range lies past the end of the part, `None` when the server
    /// has no such message. An answer without the section only reports other
    /// news of the message, such as a flag another client set meanwhile.
    fn ranged(answer: &Answer, uid: Uid, section: &str, binary: bool) -> Option<Vec<u8>> {
        let section = section.to_ascii_uppercase();
        answer.untagged.iter().find_map(|line| {
            let Some(Response::Fetch(fetch)) = response::parse(line) else {
                return None;
            };
            if fetch.uid != Some(uid) {
                return None;
            }
            let found = if binary { &fetch.binary } else { &fetch.body };
            let (_, data) = found.iter().find(|(have, _)| *have == section)?;
            Some(data.as_deref().map(<[u8]>::to_vec).unwrap_or_default())
        })
    }

    /// Marks the mailboxes that lie in another user's or a shared
    /// namespace (RFC 2342), and with ACL asks what the account may do in
    /// each of them (`MYRIGHTS`, RFC 4314). A mailbox whose rights the
    /// server will not tell keeps `None`: the server decides, as before.
    fn mark_shared(
        &mut self,
        mailboxes: &mut [RemoteMailbox],
        listed: Option<HashMap<String, MailboxRights>>,
    ) -> Result<(), RemoteError> {
        if self.foreign.is_none() {
            let namespaces = match self.namespace() {
                Ok(namespaces) => Some(namespaces),
                // Which mailboxes are shared then stays unknown: asked
                // again next time when the server only put it off.
                Err(error) if self.spares_others(&error) => {
                    error.is_refusal().then(Namespaces::default)
                }
                Err(error) => return Err(error),
            };
            self.foreign = namespaces.map(|namespaces| {
                namespaces
                    .other_users
                    .into_iter()
                    .chain(namespaces.shared)
                    .map(|namespace| namespace.prefix)
                    .filter(|prefix| !prefix.is_empty())
                    .collect()
            });
        }
        let prefixes = self.foreign.clone().unwrap_or_default();
        for mailbox in mailboxes.iter_mut() {
            mailbox.shared = prefixes
                .iter()
                .any(|prefix| within(&mailbox.remote, prefix));
        }
        if !self.features.acl {
            return Ok(());
        }
        if let Some(listed) = listed {
            for mailbox in mailboxes
                .iter_mut()
                .filter(|mailbox| mailbox.shared && mailbox.selectable)
            {
                mailbox.rights = listed.get(mailbox::key(&mailbox.remote)).copied();
            }
            return Ok(());
        }
        let mut asked = Vec::new();
        for mailbox in mailboxes
            .iter_mut()
            .filter(|mailbox| mailbox.shared && mailbox.selectable)
        {
            // A name no quoted string can hold cannot be asked about.
            if let Ok(command) = Command::new("MYRIGHTS").mailbox(&mailbox.remote) {
                asked.push((mailbox, command));
            }
        }
        let commands: Vec<Command<'_>> = asked.iter().map(|(_, command)| command.clone()).collect();
        let answers = self.exec_each(&commands)?;
        for ((mailbox, _), answer) in asked.into_iter().zip(answers) {
            if answer.completion.status != Status::Ok {
                continue;
            }
            mailbox.rights = answer
                .untagged
                .iter()
                .find_map(|line| match response::parse(line) {
                    Some(Response::MyRights { rights, .. }) => {
                        Some(MailboxRights::from_letters(&rights))
                    }
                    _ => None,
                });
        }
        Ok(())
    }
}

/// `rights` with each letter replaced by those `letters` gives for it, or
/// kept where it gives none; each letter once.
fn translate_rights(rights: &str, letters: impl Fn(char) -> &'static str) -> String {
    let mut all = String::with_capacity(rights.len());
    let mut add = |right: char| {
        if !all.contains(right) {
            all.push(right);
        }
    };
    for right in rights.chars() {
        match letters(right) {
            "" => add(right),
            others => others.chars().for_each(&mut add),
        }
    }
    all
}

/// Whether an untagged answer reports a change in the selected mailbox.
fn is_change(answer: &Response<'_>) -> bool {
    matches!(
        answer,
        Response::Exists(_) | Response::Expunge | Response::Fetch(_) | Response::Vanished { .. }
    )
}

/// The rights the `MYRIGHTS` answers of a `LIST ... RETURN (MYRIGHTS)` carry
/// (RFC 8440), by the [`key`](mailbox::key) of the mailbox.
fn listed_rights(answer: &Answer) -> HashMap<String, MailboxRights> {
    answer
        .untagged
        .iter()
        .filter_map(|line| match response::parse(line) {
            Some(Response::MyRights { mailbox, rights }) => Some((
                mailbox::key(&mailbox).to_owned(),
                MailboxRights::from_letters(&rights),
            )),
            _ => None,
        })
        .collect()
}

/// The color the `METADATA` answers of a `LIST ... RETURN (METADATA (...))`
/// carry (RFC 9590), by the [`key`](mailbox::key) of the mailbox; `None` for a
/// mailbox without one.
fn listed_colors(answer: &Answer) -> HashMap<String, Option<MailboxColor>> {
    let mut entries: HashMap<String, Vec<(String, Option<String>)>> = HashMap::new();
    for line in &answer.untagged {
        if let Some(Response::Metadata {
            mailbox,
            entries: found,
        }) = response::parse(line)
        {
            entries
                .entry(mailbox::key(&mailbox).to_owned())
                .or_default()
                .extend(found);
        }
    }
    entries
        .into_iter()
        .map(|(mailbox, entries)| (mailbox, color_in(entries)))
        .collect()
}

/// The color a `GETMETADATA` answer carries: FluxMail's own entry, else the
/// plain one.
fn color_of(answer: &Answer) -> Option<MailboxColor> {
    color_in(
        answer
            .untagged
            .iter()
            .filter_map(|line| match response::parse(line) {
                Some(Response::Metadata { entries, .. }) => Some(entries),
                _ => None,
            })
            .flatten(),
    )
}

/// The color among metadata `entries`: FluxMail's own, else the plain one.
fn color_in(entries: impl IntoIterator<Item = (String, Option<String>)>) -> Option<MailboxColor> {
    let mut own = None;
    let mut plain = None;
    for (name, value) in entries {
        let Some(value) = value else { continue };
        if name.eq_ignore_ascii_case(COLOR_ENTRY) {
            own = own_color(&value);
        } else if name.eq_ignore_ascii_case(PLAIN_COLOR_ENTRY) {
            plain = plain_color(&value);
        }
    }
    own.or(plain)
}

/// FluxMail's own value: the text color and the background, joined by a
/// comma.
fn own_color(value: &str) -> Option<MailboxColor> {
    let (text, background) = value.split_once(',')?;
    (!text.is_empty() && !background.is_empty()).then(|| MailboxColor {
        text: text.to_owned(),
        background: background.to_owned(),
    })
}

/// A plain `#rrggbb` background; the text color is whichever of black and
/// white reads on it.
fn plain_color(value: &str) -> Option<MailboxColor> {
    let digits = value.strip_prefix('#').filter(|digits| digits.len() == 6)?;
    let channel = |at: usize| {
        digits
            .get(at..at.saturating_add(2))
            .and_then(|pair| u32::from_str_radix(pair, 16).ok())
    };
    let (red, green, blue) = (channel(0)?, channel(2)?, channel(4)?);
    // Rec. 601 luma, scaled by 1000 to stay in integers.
    let luma = red
        .saturating_mul(299)
        .saturating_add(green.saturating_mul(587))
        .saturating_add(blue.saturating_mul(114));
    let ink: u8 = if luma > 140_000 { u8::MIN } else { u8::MAX };
    Some(MailboxColor {
        text: format!("#{ink:02x}{ink:02x}{ink:02x}"),
        background: value.to_owned(),
    })
}

/// Whether the server decodes this part's transfer encoding when asked for
/// it as `BINARY` (RFC 3516): base64 and quoted-printable leaves. A
/// multipart or an embedded message has no content of its own to decode.
fn server_decodes(part: &BodyPart) -> bool {
    matches!(
        part.encoding,
        PartEncoding::Base64 | PartEncoding::QuotedPrintable
    ) && !part.mime_type.starts_with("multipart/")
        && part.mime_type != "message/rfc822"
}

/// Whether the mailbox named `remote` lies in the namespace `prefix`
/// (`Other Users/`): under it, or the folder that holds the namespace.
fn within(remote: &str, prefix: &str) -> bool {
    remote.starts_with(prefix)
        || prefix
            .strip_prefix(remote)
            .is_some_and(|rest| rest.chars().count() == 1)
}

/// The quotas that the answers to `GETQUOTAROOT` and `GETQUOTA` carry.
#[derive(Default)]
struct QuotaAnswers {
    /// The roots a `QUOTA` answer reported, each once.
    reported: Vec<QuotaRoot>,
    /// The roots a `QUOTAROOT` answer named.
    named: Vec<String>,
}

impl QuotaAnswers {
    fn add(&mut self, answer: &Answer) {
        for line in &answer.untagged {
            match response::parse(line) {
                Some(Response::QuotaRoot(roots)) => {
                    for root in roots {
                        if !self.named.contains(&root) {
                            self.named.push(root);
                        }
                    }
                }
                Some(Response::Quota { root, resources }) => {
                    // A root reported again says the same.
                    if self.reported.iter().any(|known| known.root == root) {
                        continue;
                    }
                    let mut quotas = Vec::new();
                    let mut others = Vec::new();
                    for (name, used, limit) in resources {
                        match quota_resource(&name) {
                            Some((resource, unit)) => quotas.push(Quota {
                                root: root.clone(),
                                resource,
                                used: used.saturating_mul(unit),
                                limit: Some(limit.saturating_mul(unit)),
                            }),
                            None => others.push(OtherQuota {
                                resource: name,
                                used,
                                limit,
                            }),
                        }
                    }
                    self.reported.push(QuotaRoot {
                        root,
                        quotas,
                        others,
                    });
                }
                _ => {}
            }
        }
    }

    /// The roots named and not yet reported.
    fn unreported(&self) -> Vec<String> {
        self.named
            .iter()
            .filter(|root| !self.reported.iter().any(|known| known.root == **root))
            .cloned()
            .collect()
    }
}

/// Whether `name` can stand in a command as it is (an IMAP `atom`).
fn is_atom(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !b"(){%*\"\\]".contains(&byte))
}

/// Whether the keyword `name` is a Gmail label: not a flag (`\...`) and not
/// one of the reserved `$...` control keywords. Other `$` names (such as
/// `$Two Words`) are ordinary Gmail labels.
fn is_label(name: &str) -> bool {
    !name.starts_with('\\') && !is_control_keyword(name)
}

/// The `$...` keywords that name control state rather than a Gmail label.
fn is_control_keyword(name: &str) -> bool {
    [
        "$junk",
        "$notjunk",
        "$phishing",
        "$mdnsent",
        "$forwarded",
        "$seen",
        "$flagged",
        "$answered",
        "$draft",
        "$deleted",
        "$recent",
    ]
    .iter()
    .any(|control| name.eq_ignore_ascii_case(control))
}

/// The name `SETQUOTA` gives `resource` and the bytes or items one of its
/// units counts: the inverse of [`quota_resource`].
fn quota_resource_name(resource: QuotaResource) -> (&'static str, u64) {
    match resource {
        QuotaResource::Storage => ("STORAGE", 1024),
        QuotaResource::Messages => ("MESSAGE", 1),
        QuotaResource::Mailboxes => ("MAILBOX", 1),
        QuotaResource::AnnotationStorage => ("ANNOTATION-STORAGE", 1024),
    }
}

/// The resource a `QUOTA` answer names and the number of bytes or items its
/// numbers count (RFC 9208 section 5: storage is counted in units of 1024
/// octets).
fn quota_resource(name: &str) -> Option<(QuotaResource, u64)> {
    match name {
        "STORAGE" => Some((QuotaResource::Storage, 1024)),
        "MESSAGE" => Some((QuotaResource::Messages, 1)),
        "MAILBOX" => Some((QuotaResource::Mailboxes, 1)),
        "ANNOTATION-STORAGE" => Some((QuotaResource::AnnotationStorage, 1024)),
        _ => None,
    }
}
