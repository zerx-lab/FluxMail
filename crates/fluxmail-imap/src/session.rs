//! A logged-in IMAP connection as the engine's [`MailSession`].

use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{
    BodyPart, FlagState, FlagUpdate, IdleOutcome, Interrupt, MailSession, MailboxStatus, Namespace,
    Namespaces, PartEncoding, QresyncSelect, QresyncState, RemoteError, RemoteErrorKind,
    RemoteMailbox, RemoteMessage, SelectedMailbox, SessionFeatures, Uid,
};
use fluxmail_proto::{MessageFlags, Quota, QuotaResource, SearchCriteria};

use crate::client::{Answer, Client, IdleStart};
use crate::command::{self, Command, expand, pairs, top_uids, uid_sets};
use crate::error::{no_connection, protocol};
use crate::response::{self, Code, Response, Status};
use crate::transport::Link;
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
        }
    }

    /// Learns what the server offers, switches on what the session uses
    /// (compression, QRESYNC, UTF8=ACCEPT), then tells the server who the
    /// client is when it asks to know. A server that refuses any of that is
    /// not an error: only a lost connection is.
    pub(crate) fn introduce(&mut self) -> Result<(), RemoteError> {
        let answer = self.exec(&Command::new("CAPABILITY"))?;
        let capabilities = login::capabilities_in(&answer);
        self.features = capabilities.features();
        self.client.set_literal_plus(self.features.literal_plus);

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
            match self.exec(&Command::new(IDENTIFY)) {
                Err(error) if error.kind == RemoteErrorKind::Protocol => {}
                outcome => {
                    outcome?;
                }
            }
        }
        let mut enable = Vec::new();
        if capabilities.has("IMAP4rev2") {
            if capabilities.has("IMAP4rev1") {
                // RFC 9051 Appendix A requires ENABLE on dual-revision servers.
                if !self.features.uid_move || !self.features.uidplus {
                    enable.push("IMAP4rev2");
                }
            } else {
                self.rev2 = true;
            }
        }
        if capabilities.has("QRESYNC") {
            enable.push("QRESYNC");
        }
        if capabilities.has("UTF8=ACCEPT") {
            enable.push("UTF8=ACCEPT");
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
                    }
                }
            }
        }
        if self.rev2 {
            // RFC 9051 folds MOVE, UIDPLUS and LIST-EXTENDED into the base
            // protocol. In particular, LIST replaces the obsolete LSUB.
            self.features.uid_move = true;
            self.features.uidplus = true;
            self.features.list_extended = true;
        }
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

    /// Sends `command` and returns its answer when the server said `OK`.
    fn exec(&mut self, command: &Command<'_>) -> Result<Answer, RemoteError> {
        let answer = self.exchange(command)?;
        answer.ok().map_err(|error| self.failed(error))
    }

    /// Sends all `commands` before reading an answer; every one must be
    /// `OK`.
    fn exec_all(&mut self, commands: &[Command<'_>]) -> Result<Vec<Answer>, RemoteError> {
        self.check_open()?;
        let answers = match self.client.pipeline(commands) {
            Ok(answers) => answers,
            Err(error) => return Err(self.failed(error)),
        };
        let mut checked = Vec::with_capacity(answers.len());
        for (answer, command) in answers.into_iter().zip(commands) {
            self.track(&answer.untagged, command);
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
                } else if word.eq_ignore_ascii_case(b"FETCH") {
                    self.report_selected(!fetching);
                }
                continue;
            }
            let named = line
                .get(2)
                .is_some_and(|byte| matches!(byte.to_ascii_uppercase(), b'V' | b'S'));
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
        found.sort_unstable_by_key(|range| *range.start());
        let mut merged: Vec<RangeInclusive<Uid>> = Vec::with_capacity(found.len());
        for range in found {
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

    /// `UID SEARCH` of the uids in `uids`, compact when the server can.
    fn search_range(
        &mut self,
        uids: &RangeInclusive<Uid>,
    ) -> Result<Vec<RangeInclusive<Uid>>, RemoteError> {
        let mut command = Command::new("UID SEARCH");
        if self.features.esearch {
            command = command.arg("RETURN (ALL)");
        }
        let command = command.arg(&format!("UID {}:{}", uids.start(), uids.end()));
        let answer = self.exec(&command)?;
        Ok(Self::ranges_of(&answer))
    }

    /// `COPYUID` of an answer: the code of an untagged `OK` (what `MOVE`
    /// sends) or of the tagged completion (`COPY`).
    fn copied(answer: &Answer) -> Vec<(Uid, Uid)> {
        let from_untagged = answer.untagged.iter().find_map(|line| {
            match response::parse(line) {
                Some(Response::State(completion)) => completion.code,
                _ => None,
            }
            .filter(|code| matches!(code, Code::CopyUid { .. }))
        });
        match from_untagged.or_else(|| answer.completion.code.clone()) {
            Some(Code::CopyUid { from, to, .. }) => pairs(&from, &to),
            _ => Vec::new(),
        }
    }

    fn require_uid_expunge(&self) -> Result<(), RemoteError> {
        if self.features.uidplus {
            Ok(())
        } else {
            Err(protocol("the server does not support UID EXPUNGE"))
        }
    }

    /// Marks and expunges only the requested UIDs. The caller has checked
    /// that UID EXPUNGE is available before sending any mutating command.
    fn delete_marked(&mut self, sets: &[String]) -> Result<(), RemoteError> {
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
        let commands: Vec<Command<'_>> = uid_sets(uids)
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
                refused.extend(expand(ranges));
            }
        }
        Ok(refused)
    }

    /// The envelopes of the messages with these `uids` (at least one), one
    /// pipelined `UID FETCH` per set, uid ascending.
    fn envelopes_of(&mut self, uids: &[Uid]) -> Result<Vec<RemoteMessage>, RemoteError> {
        let items = message::envelope_items(self.features);
        let commands: Vec<Command<'_>> = uid_sets(uids)
            .iter()
            .map(|set| Command::new("UID FETCH").arg(set).arg(&items))
            .collect();
        let mut messages = Vec::with_capacity(uids.len());
        for answer in self.exec_all(&commands)? {
            messages.extend(message::envelopes(
                &answer,
                Uid::MIN,
                self.features.utf8_accept,
            ));
        }
        messages.sort_unstable_by_key(|message| message.uid);
        Ok(messages)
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
            .map(|part| {
                binary
                    && matches!(
                        part.encoding,
                        PartEncoding::Base64 | PartEncoding::QuotedPrintable
                    )
                    && !part.mime_type.starts_with("multipart/")
                    && part.mime_type != "message/rfc822"
            })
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
                let data = found
                    .iter()
                    .find(|(have, _)| *have == section)
                    .and_then(|(_, data)| data.as_deref());
                *content = data.map(|data| {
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
}

fn interrupted() -> RemoteError {
    no_connection("the session was interrupted")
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

impl MailSession for ImapSession {
    fn features(&self) -> SessionFeatures {
        self.features
    }

    fn list(&mut self) -> Result<Vec<RemoteMailbox>, RemoteError> {
        let list = mailbox::list_command(self.features);
        self.check_open()?;
        if self.features.list_extended {
            let answer = self.exec(&list)?;
            return Ok(mailbox::parse_list(&[&answer], self.utf8_mailboxes()));
        }
        // Without LIST-EXTENDED the subscriptions are a second list.
        let answers = self.exec_all(&[list, mailbox::lsub_command()])?;
        let answers: Vec<&Answer> = answers.iter().collect();
        Ok(mailbox::parse_list(&answers, self.utf8_mailboxes()))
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
        let command = Command::new("STATUS")
            .mailbox(remote)?
            .arg(mailbox::status_items(self.features));
        let answer = self.exec(&command)?;
        mailbox::parse_status(&answer)
    }

    fn select(&mut self, remote: &str) -> Result<SelectedMailbox, RemoteError> {
        self.selected = None;
        let mut command = Command::new("SELECT").mailbox(remote)?;
        if self.features.condstore {
            command = command.arg("(CONDSTORE)");
        }
        let answer = self.exec(&command)?;
        let selected = mailbox::parse_select(&answer)?;
        self.selected = Some(Selected {
            remote: remote.to_owned(),
            uid_validity: selected.uid_validity,
            exists: Some(selected.exists),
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
        let answer = self.exec(&command)?;
        Ok(message::envelopes(
            &answer,
            Uid::MIN,
            self.features.utf8_accept,
        ))
    }

    fn fetch_from(&mut self, from: Uid) -> Result<Vec<RemoteMessage>, RemoteError> {
        let command = Command::new("UID FETCH")
            .arg(&format!("{from}:*"))
            .arg(&message::envelope_items(self.features));
        let answer = self.exec(&command)?;
        Ok(message::envelopes(&answer, from, self.features.utf8_accept))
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
        let items = match changed_since {
            Some(mod_seq) => format!("(UID FLAGS) (CHANGEDSINCE {mod_seq})"),
            None => String::from("(UID FLAGS)"),
        };
        let command = Command::new("UID FETCH")
            .arg(&format!("{}:{}", uids.start(), uids.end()))
            .arg(&items);
        let answer = self.exec(&command)?;
        Ok(message::flag_states(&answer, &uids))
    }

    fn search_uids(&mut self, uids: RangeInclusive<Uid>) -> Result<Vec<Uid>, RemoteError> {
        // `lo:hi` with `lo` above `hi` means the same as the other way round
        // in IMAP, which an empty range does not.
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        Ok(expand(&self.search_range(&uids)?))
    }

    fn search(&mut self, criteria: &SearchCriteria) -> Result<Vec<Uid>, RemoteError> {
        let search = search::command(criteria, self.features)?;
        let answer = self.exec(&search.command)?;
        let found = expand(&Self::ranges_of(&answer));
        let Some(wanted) = search.attachments else {
            return Ok(found);
        };
        // The server cannot search for attachments: read the structures.
        let commands: Vec<Command<'_>> = uid_sets(&found)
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

    fn store_flags(&mut self, updates: &[FlagUpdate]) -> Result<Vec<Uid>, RemoteError> {
        let mut refused = Vec::new();
        for batch in store::batches(updates)? {
            let unchanged = batch.unchanged_since.filter(|_| self.features.condstore);
            if batch.remove.is_empty() {
                refused.extend(self.store_operation(
                    &batch.uids,
                    "+FLAGS.SILENT",
                    &batch.add,
                    unchanged,
                )?);
                continue;
            }
            // Clearing goes first and carries the condition; what the
            // server refused is left alone by the adding that follows, which
            // would fail the same way after the clearing changed the message.
            let skipped =
                self.store_operation(&batch.uids, "-FLAGS.SILENT", &batch.remove, unchanged)?;
            if !batch.add.is_empty() {
                let targets: Vec<Uid> = batch
                    .uids
                    .iter()
                    .copied()
                    .filter(|uid| !skipped.contains(uid))
                    .collect();
                if !targets.is_empty() {
                    self.store_operation(&targets, "+FLAGS.SILENT", &batch.add, None)?;
                }
            }
            refused.extend(skipped);
        }
        refused.sort_unstable();
        refused.dedup();
        Ok(refused)
    }

    fn move_messages(&mut self, uids: &[Uid], to: &str) -> Result<Vec<(Uid, Uid)>, RemoteError> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let command = if self.features.uid_move {
            "UID MOVE"
        } else {
            // Refuse before copying if the source cannot be removed by UID.
            self.require_uid_expunge()?;
            "UID COPY"
        };
        let sets = uid_sets(uids);
        let mut moved = Vec::new();
        for set in &sets {
            let answer = self.exec(&Command::new(command).arg(set).mailbox(to)?)?;
            moved.extend(Self::copied(&answer));
        }
        if !self.features.uid_move {
            // Nothing is deleted unless all copies worked.
            self.delete_marked(&sets)?;
        }
        Ok(moved)
    }

    fn copy_messages(&mut self, uids: &[Uid], to: &str) -> Result<Vec<(Uid, Uid)>, RemoteError> {
        let mut copied = Vec::new();
        for set in uid_sets(uids) {
            let answer = self.exec(&Command::new("UID COPY").arg(&set).mailbox(to)?)?;
            copied.extend(Self::copied(&answer));
        }
        Ok(copied)
    }

    fn expunge(&mut self, uids: &[Uid]) -> Result<(), RemoteError> {
        if uids.is_empty() {
            return Ok(());
        }
        self.require_uid_expunge()?;
        self.delete_marked(&uid_sets(uids))
    }

    fn append(
        &mut self,
        remote: &str,
        raw: &[u8],
        flags: MessageFlags,
        keywords: &[String],
        internal_date: Option<i64>,
    ) -> Result<Option<(u32, Uid)>, RemoteError> {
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

        let mut command = Command::new("APPEND").mailbox(remote)?;
        if !names.is_empty() {
            command = command.arg(&format!("({names})"));
        }
        if let Some(date) = internal_date {
            command = command.arg(&format!("\"{}\"", datetime::format(date)));
        }
        command = if self.features.utf8_accept && header_is_utf8(raw) {
            command.arg("UTF8 (").literal(raw, true).raw(")")
        } else {
            command.raw(" ").literal(raw, false)
        };
        let answer = self.exec(&command)?;
        Ok(match answer.completion.code {
            Some(Code::AppendUid { uid_validity, uid }) => Some((uid_validity, uid)),
            _ => None,
        })
    }

    fn create(&mut self, name: &str) -> Result<String, RemoteError> {
        let remote = self.server_name(name);
        self.exec(&Command::new("CREATE").mailbox(&remote)?)?;
        Ok(remote)
    }

    fn rename(&mut self, remote: &str, name: &str) -> Result<String, RemoteError> {
        let renamed = self.server_name(name);
        self.exec(&Command::new("RENAME").mailbox(remote)?.mailbox(&renamed)?)?;
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| selected.remote == remote)
        {
            self.selected = None;
        }
        Ok(renamed)
    }

    fn delete(&mut self, remote: &str) -> Result<(), RemoteError> {
        self.exec(&Command::new("DELETE").mailbox(remote)?)?;
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| selected.remote == remote)
        {
            self.selected = None;
        }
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

    fn quota(&mut self, remote: &str) -> Result<Vec<Quota>, RemoteError> {
        if !self.features.quota {
            return Err(protocol("the server does not offer QUOTA"));
        }
        let answer = self.exec(&Command::new("GETQUOTAROOT").mailbox(remote)?)?;
        let mut quotas = Vec::new();
        for line in &answer.untagged {
            let Some(Response::Quota { root, resources }) = response::parse(line) else {
                continue;
            };
            for (name, used, limit) in resources {
                // STORAGE is counted in units of 1024 octets (RFC 9208).
                let (resource, unit) = match name.as_str() {
                    "STORAGE" => (QuotaResource::Storage, 1024),
                    "MESSAGE" => (QuotaResource::Messages, 1),
                    _ => continue,
                };
                quotas.push(Quota {
                    root: root.clone(),
                    resource,
                    used: used.saturating_mul(unit),
                    limit: limit.saturating_mul(unit),
                });
            }
        }
        Ok(quotas)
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
        let command = if groups.is_empty() {
            Command::new("NOTIFY NONE")
        } else {
            Command::new("NOTIFY SET").arg(&groups.join(" "))
        };
        self.exec(&command)?;
        self.notify = !groups.is_empty();
        self.changed.clear();
        Ok(())
    }

    fn wait_changes(&mut self, timeout: Duration) -> Result<Vec<String>, RemoteError> {
        self.check_open()?;
        if !self.notify {
            return Err(protocol("NOTIFY is not set"));
        }
        if !self.changed.is_empty() {
            return Ok(std::mem::take(&mut self.changed));
        }
        let timeout = timeout.clamp(MIN_IDLE, MAX_IDLE);
        self.client
            .begin_wait(timeout)
            .map_err(|e| self.failed(e))?;
        let outcome = self.collect_changes();
        let ended = self.client.end_wait();
        outcome.and(ended).map_err(|error| self.failed(error))?;
        Ok(std::mem::take(&mut self.changed))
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

        // The wire enforces `timeout` across servers' keepalive lines.
        self.client
            .begin_wait(timeout)
            .map_err(|e| self.failed(e))?;
        let mut changed = false;
        let mut hung_up = false;
        let waited = loop {
            match self.client.read_until_deadline() {
                Ok(Some(line)) => {
                    match response::parse(&line) {
                        Some(
                            Response::Exists(_)
                            | Response::Expunge
                            | Response::Fetch(_)
                            | Response::Vanished { .. },
                        ) => changed = true,
                        Some(Response::State(completion)) if completion.status == Status::Bye => {
                            hung_up = true;
                        }
                        _ => {}
                    }
                    untagged.push(line);
                    if changed || hung_up {
                        break Ok(());
                    }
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
            )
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
}

impl ImapSession {
    /// Reads what the server pushes until something worth reporting came
    /// in, the wait ran out, or the connection ended. Reports everything
    /// that is already read, so a burst is one answer.
    fn collect_changes(&mut self) -> Result<(), RemoteError> {
        loop {
            let Some(line) = self.client.read_until_deadline()? else {
                return Ok(());
            };
            self.push_news(&line)?;
            if self.changed.is_empty() {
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
}
