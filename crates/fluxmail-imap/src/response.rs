//! What a server sends, one framed response at a time (RFC 3501 section 7
//! and the extensions this crate uses).
//!
//! The parser is lenient where servers differ and strict where a wrong
//! reading would corrupt state: an answer it does not know is
//! [`Response::Other`]; one it knows but cannot read is `None`.

use std::borrow::Cow;
use std::ops::RangeInclusive;

use fluxmail_engine::{BodyPart, Disposition, Namespace, Namespaces, PartEncoding};

use crate::datetime;

/// How deeply lists may nest: a body structure of a real message stays far
/// below it, a hostile one must not exhaust the stack.
const MAX_DEPTH: usize = 32;

/// The status of an answer: `OK`, `NO`, `BAD`, and for untagged ones also
/// `BYE` and `PREAUTH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Ok,
    No,
    Bad,
    Bye,
    PreAuth,
}

/// A status answer with its optional response code and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Completion {
    pub(crate) status: Status,
    pub(crate) code: Option<Code>,
    pub(crate) text: String,
}

/// The response codes (`[...]` after the status) this crate acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Code {
    Capability(Vec<String>),
    UidValidity(u32),
    UidNext(u32),
    HighestModSeq(u64),
    /// `APPENDUID uidvalidity uids`: the uids of the messages stored, in the
    /// order they were sent (one for an `APPEND`, a set for MULTIAPPEND).
    AppendUid {
        uid_validity: u32,
        uids: Vec<RangeInclusive<u32>>,
    },
    /// `COPYUID uidvalidity from to`.
    CopyUid {
        uid_validity: u32,
        from: Vec<RangeInclusive<u32>>,
        to: Vec<RangeInclusive<u32>>,
    },
    /// `MODIFIED uids` (RFC 7162): messages a conditional `STORE` skipped.
    Modified(Vec<RangeInclusive<u32>>),
    /// `PERMANENTFLAGS (...)`: the flags and keywords the selected mailbox
    /// keeps, with whether it also takes new keywords (`\*`).
    PermanentFlags {
        flags: Vec<String>,
        new_keywords: bool,
    },
    /// `INPROGRESS (tag current total)` (RFC 9585): how far a slow command
    /// has come; each part is `None` for `NIL`.
    InProgress {
        tag: Option<String>,
        current: Option<u32>,
        total: Option<u32>,
    },
    /// Any other code, by its name in uppercase.
    /// `MESSAGELIMIT limit [uid]` (RFC 9738): the command reached the most
    /// messages the server processes at once. The uid is the lowest one it
    /// processed, going from the highest down.
    MessageLimit(Option<u32>),
    Other(String),
}

impl Code {
    /// Whether this is the code `name` (in uppercase) that the crate has no
    /// variant of.
    pub(crate) fn named(&self, name: &str) -> bool {
        matches!(self, Self::Other(other) if other == name)
    }

    fn parse(text: &str) -> Self {
        let mut words = text.split_whitespace();
        let name = words.next().unwrap_or_default().to_ascii_uppercase();
        match name.as_str() {
            "CAPABILITY" => Self::Capability(words.map(str::to_ascii_uppercase).collect()),
            "PERMANENTFLAGS" => {
                let rest = text.get(name.len()..).unwrap_or_default();
                let inner = rest.trim().trim_start_matches('(').trim_end_matches(')');
                let mut flags: Vec<String> = inner.split_whitespace().map(str::to_owned).collect();
                let before = flags.len();
                flags.retain(|flag| flag != "\\*");
                Self::PermanentFlags {
                    new_keywords: flags.len() != before,
                    flags,
                }
            }
            "INPROGRESS" => {
                let rest = text.get(name.len()..).unwrap_or_default();
                let inner = rest.trim().trim_start_matches('(').trim_end_matches(')');
                let mut parts = inner.split_whitespace();
                let tag = parts
                    .next()
                    .map(|tag| tag.trim_matches('"'))
                    .filter(|tag| !tag.eq_ignore_ascii_case("NIL"))
                    .map(str::to_owned);
                Self::InProgress {
                    tag,
                    current: number(parts.next()),
                    total: number(parts.next()),
                }
            }
            "UIDVALIDITY" => number(words.next()).map_or(Self::Other(name), Self::UidValidity),
            "UIDNEXT" => number(words.next()).map_or(Self::Other(name), Self::UidNext),
            "HIGHESTMODSEQ" => number(words.next()).map_or(Self::Other(name), Self::HighestModSeq),
            "MESSAGELIMIT" => Self::MessageLimit(number(words.nth(1))),
            "APPENDUID" => {
                let uid_validity = number(words.next());
                let uids = words.next().and_then(uid_set);
                match (uid_validity, uids) {
                    (Some(uid_validity), Some(uids)) => Self::AppendUid { uid_validity, uids },
                    _ => Self::Other(name),
                }
            }
            "COPYUID" => {
                let uid_validity = number(words.next());
                let from = words.next().and_then(uid_set);
                let to = words.next().and_then(uid_set);
                match (uid_validity, from, to) {
                    (Some(uid_validity), Some(from), Some(to)) => Self::CopyUid {
                        uid_validity,
                        from,
                        to,
                    },
                    _ => Self::Other(name),
                }
            }
            "MODIFIED" => words
                .next()
                .and_then(uid_set)
                .map_or(Self::Other(name), Self::Modified),
            _ => Self::Other(name),
        }
    }
}

fn number<T: std::str::FromStr>(word: Option<&str>) -> Option<T> {
    word.and_then(|word| word.parse().ok())
}

/// A uid set as servers answer with it (`1:3,5`), each range ascending.
/// `None` for anything but numbers.
pub(crate) fn uid_set(text: &str) -> Option<Vec<RangeInclusive<u32>>> {
    text.split(',')
        .map(|part| {
            let (first, last) = part.split_once(':').unwrap_or((part, part));
            let first: u32 = first.parse().ok()?;
            let last: u32 = last.parse().ok()?;
            Some(first.min(last)..=first.max(last))
        })
        .collect()
}

/// The answers of one kind of command or the unsolicited ones, parsed.
#[derive(Debug)]
pub(crate) enum Response<'a> {
    /// `+ ...`: the server asks for more of the command.
    Continue,
    /// `tag status ...`: the end of a command.
    Tagged {
        tag: &'a [u8],
        completion: Completion,
    },
    /// `* OK`, `* NO`, `* BAD`, `* BYE`, `* PREAUTH`.
    State(Completion),
    Capability(Vec<String>),
    Enabled(Vec<String>),
    Exists(u32),
    Expunge,
    Vanished {
        earlier: bool,
        uids: Vec<RangeInclusive<u32>>,
    },
    Fetch(Box<Fetch<'a>>),
    List(ListEntry),
    Status(StatusData),
    Search(Vec<u32>),
    Esearch(Esearch),
    Namespace(Namespaces),
    Quota {
        root: String,
        /// `(resource, usage, limit)`, the resource in uppercase.
        resources: Vec<(String, u64, u64)>,
    },
    /// `* QUOTAROOT "mailbox" "root" ...`: the roots of a mailbox.
    QuotaRoot(Vec<String>),
    /// `* SORT 5 2 9` (RFC 5256): uids (or numbers) in the order sorted.
    Sort(Vec<u32>),
    /// `* MYRIGHTS "Other Users/bob" lrs` (RFC 4314): what the account may
    /// do in the mailbox, as the server's rights letters. The server names
    /// the mailbox as it sends it (modified UTF-7 unless UTF-8 is on).
    MyRights {
        mailbox: String,
        rights: String,
    },
    /// `* THREAD (2)(3 6 (4 23))` (RFC 5256): each top-level group is one
    /// conversation; its numbers are uids after `UID THREAD`.
    Thread(Vec<Vec<u32>>),
    /// `* ACL "mailbox" identifier rights ...` (RFC 4314): the entries of the
    /// mailbox's access control list as `(identifier, rights letters)`. The
    /// answer to a command names the mailbox the command named.
    Acl {
        entries: Vec<(String, String)>,
    },
    /// `* LISTRIGHTS "mailbox" identifier required optional...` (RFC 4314):
    /// the rights always granted to the identifier and the groups of
    /// rights that can be granted only together.
    ListRights {
        required: String,
        optional: Vec<String>,
    },
    /// `* METADATA "mailbox" (entry value ...)` (RFC 5464): the entries a
    /// `GETMETADATA` returned, with `None` for `NIL`.
    Metadata {
        mailbox: String,
        entries: Vec<(String, Option<String>)>,
    },
    /// `* GENURLAUTH "url" ...` (RFC 4467): the URLs a `GENURLAUTH`
    /// authorized, in the order asked.
    GenUrlAuth(Vec<String>),
    /// `* URLFETCH "url" data` (RFC 4467): what an authorized URL names;
    /// `None` for `NIL`, a URL the server cannot resolve. The URL the
    /// server repeats is not kept: a client asks for one at a time.
    UrlFetch {
        data: Option<Cow<'a, [u8]>>,
    },
    /// Something this crate has no use for (`FLAGS`, `ID`, ...).
    Other,
}

/// One `LIST` or `LSUB` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListEntry {
    pub(crate) lsub: bool,
    /// As sent (`\Noselect`, `\Sent`), case kept.
    pub(crate) attributes: Vec<String>,
    pub(crate) delimiter: Option<char>,
    pub(crate) name: String,
}

impl ListEntry {
    pub(crate) fn has(&self, attribute: &str) -> bool {
        self.attributes
            .iter()
            .any(|have| have.eq_ignore_ascii_case(attribute))
    }
}

/// One `STATUS` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatusData {
    pub(crate) mailbox: String,
    /// `(item, value)`, the item in uppercase.
    pub(crate) items: Vec<(String, u64)>,
}

impl StatusData {
    pub(crate) fn get(&self, item: &str) -> Option<u64> {
        self.items
            .iter()
            .find(|(name, _)| name == item)
            .map(|(_, value)| *value)
    }
}

/// One `ESEARCH` answer (RFC 4731).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Esearch {
    /// Whether the numbers are uids (`UID` appears in the answer).
    pub(crate) uid: bool,
    pub(crate) min: Option<u32>,
    pub(crate) max: Option<u32>,
    pub(crate) count: Option<u32>,
    pub(crate) all: Vec<RangeInclusive<u32>>,
    pub(crate) mod_seq: Option<u64>,
    /// `PARTIAL (range results)` (RFC 9394): the results in the range the
    /// search asked for, empty for `NIL`. `None` when the answer has none.
    pub(crate) partial: Option<Vec<RangeInclusive<u32>>>,
    /// The mailbox of an answer to a search over several mailboxes
    /// (`MAILBOX`, RFC 7377), as the server names it.
    pub(crate) mailbox: Option<String>,
    /// The UIDVALIDITY of that mailbox.
    pub(crate) uid_validity: Option<u32>,
}

/// One `FETCH` answer: the items it carried.
#[derive(Debug, Default)]
pub(crate) struct Fetch<'a> {
    pub(crate) uid: Option<u32>,
    pub(crate) flags: Option<Vec<String>>,
    pub(crate) internal_date: Option<i64>,
    /// `SAVEDATE` (RFC 8514): when the message was saved to its mailbox;
    /// `None` for `NIL` (the server has no date for it).
    pub(crate) saved: Option<i64>,
    pub(crate) size: Option<u32>,
    /// `PREVIEW` (RFC 8970); `None` for `NIL`.
    pub(crate) preview: Option<String>,
    pub(crate) mod_seq: Option<u64>,
    pub(crate) structure: Option<BodyPart>,
    /// `BODY[section]` items: the text between the brackets in uppercase
    /// (`""`, `1.2`, `HEADER.FIELDS (DATE FROM)`) and the data; `None`
    /// for `NIL`.
    pub(crate) body: Vec<(String, Option<Cow<'a, [u8]>>)>,
    /// `BINARY[section]` items, as `body`.
    pub(crate) binary: Vec<(String, Option<Cow<'a, [u8]>>)>,
    pub(crate) gmail_thread: Option<u64>,
    pub(crate) gmail_labels: Option<Vec<String>>,
    /// `EMAILID (id)` (RFC 8474): the message's object id.
    pub(crate) email_id: Option<String>,
    /// `THREADID (id)` (RFC 8474): the object id of the message's thread;
    /// `NIL` (a server that cannot thread it) leaves it `None`.
    pub(crate) thread_id: Option<String>,
}

/// The kind of an untagged answer that starts with a number, and the
/// number, without reading the rest: for the many answers a command
/// produces that need no more than counting.
pub(crate) fn numeric(buf: &[u8]) -> Option<(u32, &[u8])> {
    let mut lexer = Lexer::new(buf);
    if !lexer.eat(b'*') {
        return None;
    }
    let number = u32::try_from(lexer.number()?).ok()?;
    Some((number, lexer.word()?))
}

/// Parses one framed response. `None` when it is malformed.
pub(crate) fn parse(buf: &[u8]) -> Option<Response<'_>> {
    let mut lexer = Lexer::new(buf);
    match lexer.peek()? {
        b'+' => Some(Response::Continue),
        b'*' => {
            lexer.bump();
            untagged(&mut lexer)
        }
        _ => {
            let tag = lexer.word()?;
            let completion = completion(&mut lexer)?;
            Some(Response::Tagged { tag, completion })
        }
    }
}

fn untagged<'a>(lexer: &mut Lexer<'a>) -> Option<Response<'a>> {
    let first = lexer.word()?;
    if let Some(number) = parse_number(first) {
        let number = u32::try_from(number).ok()?;
        let kind = lexer.word()?;
        return match kind.to_ascii_uppercase().as_slice() {
            b"EXISTS" => Some(Response::Exists(number)),
            b"EXPUNGE" => Some(Response::Expunge),
            b"FETCH" => fetch(lexer).map(|fetch| Response::Fetch(Box::new(fetch))),
            // UIDONLY (RFC 9586): the number is the uid, and the answer
            // otherwise a `FETCH`'s.
            b"UIDFETCH" => fetch(lexer).map(|mut fetch| {
                fetch.uid.get_or_insert(number);
                Response::Fetch(Box::new(fetch))
            }),
            _ => Some(Response::Other),
        };
    }
    match first.to_ascii_uppercase().as_slice() {
        b"OK" => state(lexer, Status::Ok),
        b"NO" => state(lexer, Status::No),
        b"BAD" => state(lexer, Status::Bad),
        b"BYE" => state(lexer, Status::Bye),
        b"PREAUTH" => state(lexer, Status::PreAuth),
        b"CAPABILITY" => Some(Response::Capability(words(lexer))),
        b"ENABLED" => Some(Response::Enabled(words(lexer))),
        b"LIST" => list_entry(lexer, false),
        b"LSUB" => list_entry(lexer, true),
        b"STATUS" => status_data(lexer),
        b"SEARCH" => Some(Response::Search(search_numbers(lexer))),
        b"ESEARCH" => esearch(lexer),
        b"NAMESPACE" => namespaces(lexer).map(Response::Namespace),
        b"QUOTA" => quota(lexer),
        b"QUOTAROOT" => quota_root(lexer),
        b"VANISHED" => vanished(lexer),
        b"SORT" => Some(Response::Sort(search_numbers(lexer))),
        b"MYRIGHTS" => my_rights(lexer),
        b"THREAD" => thread(lexer).map(Response::Thread),
        b"ACL" => acl(lexer),
        b"LISTRIGHTS" => list_rights(lexer),
        b"METADATA" => metadata(lexer),
        b"GENURLAUTH" => gen_url_auth(lexer),
        b"URLFETCH" => url_fetch(lexer),
        _ => Some(Response::Other),
    }
}

fn state<'a>(lexer: &mut Lexer<'_>, status: Status) -> Option<Response<'a>> {
    let mut completion = completion_text(lexer);
    completion.status = status;
    Some(Response::State(completion))
}

/// A tagged answer after its tag: the status word, code and text.
fn completion(lexer: &mut Lexer<'_>) -> Option<Completion> {
    let status = match lexer.word()?.to_ascii_uppercase().as_slice() {
        b"OK" => Status::Ok,
        b"NO" => Status::No,
        b"BAD" => Status::Bad,
        _ => return None,
    };
    let mut completion = completion_text(lexer);
    completion.status = status;
    Some(completion)
}

/// The optional `[code]` and the text of a status answer.
fn completion_text(lexer: &mut Lexer<'_>) -> Completion {
    lexer.skip_spaces();
    let mut code = None;
    if lexer.peek() == Some(b'[') {
        let rest = lexer.rest();
        if let Some(end) = rest.iter().position(|byte| *byte == b']') {
            let inner = rest.get(1..end).unwrap_or_default();
            code = Some(Code::parse(&String::from_utf8_lossy(inner)));
            lexer.pos += end + 1;
        }
    }
    let text = String::from_utf8_lossy(lexer.rest()).trim().to_owned();
    Completion {
        status: Status::Ok,
        code,
        text,
    }
}

/// The remaining words of a line in uppercase (capability names).
fn words(lexer: &mut Lexer<'_>) -> Vec<String> {
    let mut words = Vec::new();
    while let Some(word) = lexer.word() {
        words.push(String::from_utf8_lossy(word).to_ascii_uppercase());
    }
    words
}

fn list_entry<'a>(lexer: &mut Lexer<'_>, lsub: bool) -> Option<Response<'a>> {
    let attributes = lexer
        .value()?
        .list()?
        .iter()
        .filter_map(Value::string)
        .collect();
    let delimiter = lexer.value()?.string().and_then(|text| text.chars().next());
    let name = lexer.value()?.string()?;
    Some(Response::List(ListEntry {
        lsub,
        attributes,
        delimiter,
        name,
    }))
}

fn status_data<'a>(lexer: &mut Lexer<'_>) -> Option<Response<'a>> {
    let mailbox = lexer.value()?.string()?;
    let value = lexer.value()?;
    let mut items = Vec::new();
    for pair in value.list()?.chunks(2) {
        if let [name, number] = pair {
            match number {
                Value::Nil => {}
                value => items.push((name.string()?.to_ascii_uppercase(), value.number()?)),
            }
        }
    }
    Some(Response::Status(StatusData { mailbox, items }))
}

/// `* SEARCH 1 2 3`, with the trailing `(MODSEQ n)` of CONDSTORE ignored.
fn search_numbers(lexer: &mut Lexer<'_>) -> Vec<u32> {
    let mut numbers = Vec::new();
    while let Some(number) = lexer
        .word()
        .and_then(parse_number)
        .and_then(|number| u32::try_from(number).ok())
    {
        numbers.push(number);
    }
    numbers
}

fn esearch<'a>(lexer: &mut Lexer<'_>) -> Option<Response<'a>> {
    lexer.skip_spaces();
    let mut data = Esearch::default();
    if lexer.peek() == Some(b'(') {
        // `(TAG "a1" MAILBOX "INBOX" UIDVALIDITY 7)`: the correlator, and the
        // mailbox of a multi-mailbox answer (RFC 7377).
        let correlator = lexer.value()?;
        let items = correlator.list().unwrap_or_default();
        for pair in items.chunks(2) {
            let (Some(name), Some(value)) = (pair.first().and_then(Value::string), pair.get(1))
            else {
                continue;
            };
            match name.to_ascii_uppercase().as_str() {
                "MAILBOX" => data.mailbox = value.string(),
                "UIDVALIDITY" => {
                    data.uid_validity = value.number().and_then(|n| u32::try_from(n).ok());
                }
                _ => {}
            }
        }
    }
    while let Some(name) = lexer.word() {
        match name.to_ascii_uppercase().as_slice() {
            b"UID" => data.uid = true,
            b"MIN" => data.min = lexer.number().and_then(|n| u32::try_from(n).ok()),
            b"MAX" => data.max = lexer.number().and_then(|n| u32::try_from(n).ok()),
            b"COUNT" => data.count = lexer.number().and_then(|n| u32::try_from(n).ok()),
            b"MODSEQ" => data.mod_seq = lexer.number(),
            b"PARTIAL" => {
                let value = lexer.value()?;
                let results = value.list()?.get(1)?;
                data.partial = Some(match results {
                    Value::Nil => Vec::new(),
                    other => uid_set(&other.string()?)?,
                });
            }
            b"ALL" => {
                let set = lexer.word()?;
                data.all = uid_set(&String::from_utf8_lossy(set))?;
            }
            // A data item this crate does not know: its value goes too.
            _ => {
                lexer.value()?;
            }
        }
    }
    Some(Response::Esearch(data))
}

/// `* NAMESPACE (("" "/")) NIL NIL`.
fn namespaces(lexer: &mut Lexer<'_>) -> Option<Namespaces> {
    let read = |lexer: &mut Lexer<'_>| -> Option<Vec<Namespace>> {
        let value = lexer.value()?;
        let Some(entries) = value.list() else {
            return Some(Vec::new());
        };
        entries
            .iter()
            .map(|entry| {
                let entry = entry.list()?;
                let prefix = entry.first()?.string()?;
                let delimiter = entry
                    .get(1)
                    .and_then(Value::string)
                    .and_then(|text| text.chars().next());
                Some(Namespace { prefix, delimiter })
            })
            .collect()
    };
    Some(Namespaces {
        personal: read(lexer)?,
        other_users: read(lexer)?,
        shared: read(lexer)?,
    })
}

/// `* QUOTA "root" (STORAGE 10 512 MESSAGE 3 100)`.
fn quota<'a>(lexer: &mut Lexer<'_>) -> Option<Response<'a>> {
    let root = lexer.value()?.string()?;
    let value = lexer.value()?;
    let mut resources = Vec::new();
    for triple in value.list()?.chunks(3) {
        if let [name, usage, limit] = triple {
            resources.push((
                name.string()?.to_ascii_uppercase(),
                usage.number()?,
                limit.number()?,
            ));
        }
    }
    Some(Response::Quota { root, resources })
}

/// `* QUOTAROOT INBOX "" "user"`: the roots after the mailbox's name.
fn quota_root<'a>(lexer: &mut Lexer<'_>) -> Option<Response<'a>> {
    lexer.value()?;
    let mut roots = Vec::new();
    while let Some(root) = lexer.value() {
        roots.push(root.string()?);
    }
    Some(Response::QuotaRoot(roots))
}

/// `* VANISHED (EARLIER) 41,43:116`.
fn vanished<'a>(lexer: &mut Lexer<'_>) -> Option<Response<'a>> {
    lexer.skip_spaces();
    let earlier = lexer.peek() == Some(b'(');
    if earlier {
        lexer.value()?;
    }
    let set = lexer.word()?;
    Some(Response::Vanished {
        earlier,
        uids: uid_set(&String::from_utf8_lossy(set))?,
    })
}

/// `* MYRIGHTS INBOX lrswipkxtea`.
fn my_rights<'a>(lexer: &mut Lexer<'_>) -> Option<Response<'a>> {
    let mailbox = lexer.value()?.string()?;
    Some(Response::MyRights {
        mailbox,
        rights: lexer.value()?.string()?,
    })
}

/// `* THREAD (2)(3 6 (4 23)(44 7 96))`: the numbers of each top-level
/// group. `None` for an answer whose parentheses do not balance or that
/// nests deeper than a real conversation does.
fn thread(lexer: &mut Lexer<'_>) -> Option<Vec<Vec<u32>>> {
    let mut groups = Vec::new();
    let mut current = Vec::new();
    let mut depth = 0_usize;
    let mut digits: Option<u32> = None;
    for &byte in lexer.rest() {
        if byte.is_ascii_digit() {
            digits = Some(
                digits
                    .unwrap_or(0)
                    .checked_mul(10)?
                    .checked_add(u32::from(byte.checked_sub(b'0')?))?,
            );
            continue;
        }
        if let Some(number) = digits.take() {
            current.push(number);
        }
        match byte {
            b'(' => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return None;
                }
            }
            b')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    groups.push(std::mem::take(&mut current));
                }
            }
            _ => {}
        }
    }
    (depth == 0).then_some(groups)
}

/// `* ACL INBOX Fred rwipslxetad Chris lrswi`.
fn acl<'a>(lexer: &mut Lexer<'_>) -> Option<Response<'a>> {
    lexer.value()?.string()?;
    let mut entries = Vec::new();
    while let Some(identifier) = lexer.value() {
        entries.push((identifier.string()?, lexer.value()?.string()?));
    }
    Some(Response::Acl { entries })
}

/// `* LISTRIGHTS INBOX smith la r swicdkxte`.
fn list_rights<'a>(lexer: &mut Lexer<'_>) -> Option<Response<'a>> {
    lexer.value()?.string()?;
    lexer.value()?.string()?;
    let required = lexer.value()?.string()?;
    let mut optional = Vec::new();
    while let Some(group) = lexer.value() {
        optional.push(group.string()?);
    }
    Some(Response::ListRights { required, optional })
}

/// `* METADATA "INBOX" (/private/comment "My comment" /private/x NIL)`. A
/// notification that only names the entries that changed carries none.
fn metadata<'a>(lexer: &mut Lexer<'_>) -> Option<Response<'a>> {
    let mailbox = lexer.value()?.string()?;
    let mut entries = Vec::new();
    if let Value::List(items) = lexer.value()? {
        for pair in items.chunks(2) {
            if let [name, value] = pair {
                entries.push((name.string()?, value.string()));
            }
        }
    }
    Some(Response::Metadata { mailbox, entries })
}

/// `* GENURLAUTH "url" "url"` (RFC 4467).
fn gen_url_auth<'a>(lexer: &mut Lexer<'_>) -> Option<Response<'a>> {
    let mut urls = Vec::new();
    while let Some(url) = lexer.value() {
        urls.push(url.string()?);
    }
    Some(Response::GenUrlAuth(urls))
}

/// `* URLFETCH "url" {n}` and the data, or `NIL` (RFC 4467).
fn url_fetch<'a>(lexer: &mut Lexer<'a>) -> Option<Response<'a>> {
    lexer.value()?.string()?;
    let data = lexer.value()?.into_data()?;
    Some(Response::UrlFetch { data })
}

fn fetch<'a>(lexer: &mut Lexer<'a>) -> Option<Fetch<'a>> {
    lexer.skip_spaces();
    if !lexer.eat(b'(') {
        return None;
    }
    let mut fetch = Fetch::default();
    loop {
        lexer.skip_spaces();
        if lexer.eat(b')') {
            return Some(fetch);
        }
        let name = lexer.word()?.to_ascii_uppercase();
        match name.as_slice() {
            b"UID" => fetch.uid = lexer.number().and_then(|n| u32::try_from(n).ok()),
            b"RFC822.SIZE" => fetch.size = lexer.number().and_then(|n| u32::try_from(n).ok()),
            b"FLAGS" => {
                let value = lexer.value()?;
                fetch.flags = Some(value.list()?.iter().filter_map(Value::string).collect());
            }
            b"INTERNALDATE" => {
                fetch.internal_date = lexer
                    .value()?
                    .string()
                    .and_then(|text| datetime::parse(&text));
            }
            b"SAVEDATE" => {
                fetch.saved = lexer
                    .value()?
                    .string()
                    .and_then(|text| datetime::parse(&text));
            }
            b"MODSEQ" => {
                let value = lexer.value()?;
                fetch.mod_seq = value.list()?.first().and_then(Value::number);
            }
            b"BODYSTRUCTURE" | b"BODY" => {
                // A structure that cannot be read, or nests deeper than
                // this reads, costs the paperclip, not the whole answer.
                let start = lexer.pos;
                fetch.structure = match lexer.value() {
                    Some(value) => value.list().and_then(root_part),
                    None => {
                        lexer.pos = start;
                        lexer.skip_value()?;
                        None
                    }
                };
            }
            b"X-GM-THRID" => fetch.gmail_thread = lexer.number(),
            b"PREVIEW" => fetch.preview = lexer.value()?.string(),
            b"EMAILID" => {
                fetch.email_id = lexer.value()?.list()?.first().and_then(Value::string);
            }
            b"THREADID" => {
                // `NIL` when the server cannot say.
                fetch.thread_id = lexer
                    .value()?
                    .list()
                    .and_then(|items| items.first())
                    .and_then(Value::string);
            }
            b"X-GM-LABELS" => {
                let value = lexer.value()?;
                fetch.gmail_labels = Some(value.list()?.iter().filter_map(Value::string).collect());
            }
            other => {
                if let Some(section) = section_of(other, b"BODY[") {
                    let data = lexer.value()?.into_data()?;
                    fetch.body.push((section, data));
                } else if let Some(section) = section_of(other, b"BINARY[") {
                    let data = lexer.value()?.into_data()?;
                    fetch.binary.push((section, data));
                } else {
                    // `ENVELOPE`, `X-GM-MSGID`, `BINARY.SIZE[1]`, ...
                    lexer.value()?;
                }
            }
        }
    }
}

/// The section of an item named `prefix` + section + `]` + anything (`<0>`),
/// in uppercase.
fn section_of(name: &[u8], prefix: &[u8]) -> Option<String> {
    let inner = name.strip_prefix(prefix)?;
    let end = inner.iter().rposition(|byte| *byte == b']')?;
    Some(String::from_utf8_lossy(inner.get(..end)?).into_owned())
}

/// The structure of a whole message: a multipart has no section of its own,
/// a single part is section `1`.
fn root_part(items: &[Value<'_>]) -> Option<BodyPart> {
    if matches!(items.first(), Some(Value::List(_))) {
        body_part(items, String::new())
    } else {
        body_part(items, String::from("1"))
    }
}

/// One part from the items of its list, under the section number `section`.
fn body_part(items: &[Value<'_>], section: String) -> Option<BodyPart> {
    if matches!(items.first(), Some(Value::List(_))) {
        let children: Vec<&[Value<'_>]> = items
            .iter()
            .map_while(|item| match item {
                Value::List(inner) => Some(inner.as_slice()),
                _ => None,
            })
            .collect();
        let rest = items.get(children.len()..)?;
        let subtype = rest.first()?.string()?.to_ascii_lowercase();
        let params = rest.get(1).map(params).unwrap_or_default();
        let disposition = rest.get(2).and_then(disposition);
        let mut parts = Vec::with_capacity(children.len());
        for (index, child) in children.into_iter().enumerate() {
            let number = if section.is_empty() {
                (index + 1).to_string()
            } else {
                format!("{section}.{}", index + 1)
            };
            parts.push(body_part(child, number)?);
        }
        return Some(BodyPart {
            section,
            mime_type: format!("multipart/{subtype}"),
            params,
            disposition,
            content_id: None,
            encoding: PartEncoding::default(),
            size: 0,
            parts,
        });
    }

    // Some servers send `NIL` for the type of a part they could not read
    // (Gmail, Exchange): it is a file of an unknown kind.
    let (kind, subtype) = match (items.first()?.string(), items.get(1)?.string()) {
        (Some(kind), Some(subtype)) => (kind.to_ascii_lowercase(), subtype.to_ascii_lowercase()),
        _ => (String::from("application"), String::from("octet-stream")),
    };
    let params = items.get(2).map(params).unwrap_or_default();
    let content_id = items
        .get(3)
        .and_then(Value::string)
        .map(|id| id.trim_matches(['<', '>']).to_owned())
        .filter(|id| !id.is_empty());
    let encoding = items
        .get(5)
        .and_then(Value::string)
        .map_or_else(PartEncoding::default, |name| encoding(&name));
    let size = items
        .get(6)
        .and_then(Value::number)
        .and_then(|size| u32::try_from(size).ok())
        .unwrap_or(0);

    // Where the extension data (MD5, disposition, ...) starts depends on
    // the fields the type adds before it.
    let (extension, parts) = if kind == "message" && subtype == "rfc822" {
        let embedded = items
            .get(8)
            .and_then(Value::list)
            .and_then(|inner| embedded_part(inner, &section));
        (10, embedded.into_iter().collect())
    } else if kind == "text" {
        (8, Vec::new())
    } else {
        (7, Vec::new())
    };
    let disposition = items.get(extension + 1).and_then(disposition);
    Some(BodyPart {
        section,
        mime_type: format!("{kind}/{subtype}"),
        params,
        disposition,
        content_id,
        encoding,
        size,
        parts,
    })
}

/// The message inside a `message/rfc822` part `section`: a multipart takes
/// the part's number for its children, a single part is its section `1`.
fn embedded_part(items: &[Value<'_>], section: &str) -> Option<BodyPart> {
    if matches!(items.first(), Some(Value::List(_))) {
        body_part(items, section.to_owned())
    } else {
        body_part(items, format!("{section}.1"))
    }
}

/// `("charset" "utf-8" "name" "a.pdf")`, the names in lowercase.
fn params(value: &Value<'_>) -> Vec<(String, String)> {
    let Some(items) = value.list() else {
        return Vec::new();
    };
    items
        .chunks(2)
        .filter_map(|pair| match pair {
            [name, value] => Some((name.string()?.to_ascii_lowercase(), value.string()?)),
            _ => None,
        })
        .collect()
}

/// `("attachment" ("filename" "a.pdf"))`.
fn disposition(value: &Value<'_>) -> Option<Disposition> {
    let items = value.list()?;
    Some(Disposition {
        kind: items.first()?.string()?.to_ascii_lowercase(),
        params: items.get(1).map(params).unwrap_or_default(),
    })
}

fn encoding(name: &str) -> PartEncoding {
    match name.to_ascii_lowercase().as_str() {
        "7bit" => PartEncoding::SevenBit,
        "8bit" => PartEncoding::EightBit,
        "binary" => PartEncoding::Binary,
        "base64" => PartEncoding::Base64,
        "quoted-printable" => PartEncoding::QuotedPrintable,
        _ => PartEncoding::Other,
    }
}

fn parse_number(word: &[u8]) -> Option<u64> {
    if word.is_empty() || !word.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(word).ok()?.parse().ok()
}

/// One token of a response: `NIL`, an atom, a string (quoted or literal)
/// or a parenthesized list.
#[derive(Debug)]
pub(crate) enum Value<'a> {
    Nil,
    Atom(&'a [u8]),
    Text(Cow<'a, [u8]>),
    List(Vec<Value<'a>>),
}

impl<'a> Value<'a> {
    fn bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Atom(bytes) => Some(bytes),
            Self::Text(bytes) => Some(bytes.as_ref()),
            Self::Nil | Self::List(_) => None,
        }
    }

    fn string(&self) -> Option<String> {
        self.bytes()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
    }

    fn number(&self) -> Option<u64> {
        self.bytes().and_then(parse_number)
    }

    fn list(&self) -> Option<&[Value<'a>]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }

    /// The content of an `nstring`: `None` inside for `NIL`; the outer
    /// `None` when this is a list.
    fn into_data(self) -> Option<Option<Cow<'a, [u8]>>> {
        match self {
            Self::Nil => Some(None),
            Self::Atom(bytes) => Some(Some(Cow::Borrowed(bytes))),
            Self::Text(bytes) => Some(Some(bytes)),
            Self::List(_) => None,
        }
    }
}

/// A cursor over one response.
struct Lexer<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.buf.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        if found {
            self.pos += 1;
        }
        found
    }

    fn skip_spaces(&mut self) {
        while self.peek() == Some(b' ') {
            self.pos += 1;
        }
    }

    fn rest(&self) -> &'a [u8] {
        self.buf.get(self.pos..).unwrap_or_default()
    }

    /// A run of characters up to a space, parenthesis or line end. A square
    /// bracket is one of them: a keyword may well hold a `[` alone.
    fn atom(&mut self) -> Option<&'a [u8]> {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|byte| !matches!(byte, b' ' | b'(' | b')' | b'\r' | b'\n'))
        {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        self.buf.get(start..self.pos)
    }

    /// Like [`atom`](Self::atom) for the name of a `FETCH` item, where square
    /// brackets keep what they enclose together
    /// (`BODY[HEADER.FIELDS (A B)]`).
    fn word(&mut self) -> Option<&'a [u8]> {
        self.skip_spaces();
        let start = self.pos;
        let mut depth = 0usize;
        while let Some(byte) = self.peek() {
            match byte {
                b'\r' | b'\n' => break,
                b'[' => depth += 1,
                b']' => depth = depth.saturating_sub(1),
                b'"' if depth > 0 => {
                    self.quoted()?;
                    continue;
                }
                b' ' | b'(' | b')' if depth == 0 => break,
                _ => {}
            }
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        self.buf.get(start..self.pos)
    }

    fn number(&mut self) -> Option<u64> {
        self.word().and_then(parse_number)
    }

    /// A quoted string, its escapes resolved.
    fn quoted(&mut self) -> Option<Cow<'a, [u8]>> {
        if !self.eat(b'"') {
            return None;
        }
        let start = self.pos;
        loop {
            match self.bump()? {
                b'"' => {
                    return self.buf.get(start..self.pos - 1).map(Cow::Borrowed);
                }
                b'\\' => break,
                b'\r' | b'\n' => return None,
                _ => {}
            }
        }
        // An escape: from here on the text is copied.
        let mut text = self.buf.get(start..self.pos - 1)?.to_vec();
        text.push(self.bump()?);
        loop {
            match self.bump()? {
                b'"' => return Some(Cow::Owned(text)),
                b'\\' => text.push(self.bump()?),
                b'\r' | b'\n' => return None,
                byte => text.push(byte),
            }
        }
    }

    /// `{n}` CRLF and the `n` bytes after it (`~{n}` for a binary one).
    fn literal(&mut self) -> Option<&'a [u8]> {
        self.eat(b'~');
        if !self.eat(b'{') {
            return None;
        }
        let digits = self.pos;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.pos += 1;
        }
        let length: usize = std::str::from_utf8(self.buf.get(digits..self.pos)?)
            .ok()?
            .parse()
            .ok()?;
        self.eat(b'+');
        if !self.eat(b'}') {
            return None;
        }
        self.eat(b'\r');
        if !self.eat(b'\n') {
            return None;
        }
        let end = self.pos.checked_add(length)?;
        let data = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(data)
    }

    /// Whether a literal starts here. A `~` may also start an atom.
    fn at_literal(&self) -> bool {
        let rest = self.rest();
        rest.starts_with(b"{") || rest.starts_with(b"~{")
    }

    /// Passes over one value however deep it nests, without recursion.
    fn skip_value(&mut self) -> Option<()> {
        let mut depth = 0usize;
        loop {
            self.skip_spaces();
            match self.peek()? {
                b'(' => {
                    self.pos += 1;
                    depth += 1;
                }
                b')' => {
                    self.pos += 1;
                    depth = depth.checked_sub(1)?;
                }
                b'"' => drop(self.quoted()?),
                _ if self.at_literal() => {
                    self.literal()?;
                }
                _ => {
                    self.atom()?;
                }
            }
            if depth == 0 {
                return Some(());
            }
        }
    }

    fn value(&mut self) -> Option<Value<'a>> {
        self.value_at(0)
    }

    fn value_at(&mut self, depth: usize) -> Option<Value<'a>> {
        self.skip_spaces();
        match self.peek()? {
            b'(' => {
                if depth >= MAX_DEPTH {
                    return None;
                }
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_spaces();
                    if self.eat(b')') {
                        return Some(Value::List(items));
                    }
                    items.push(self.value_at(depth + 1)?);
                }
            }
            b'"' => self.quoted().map(Value::Text),
            _ if self.at_literal() => self.literal().map(|data| Value::Text(Cow::Borrowed(data))),
            _ => {
                let atom = self.atom()?;
                if atom.eq_ignore_ascii_case(b"NIL") {
                    Some(Value::Nil)
                } else {
                    Some(Value::Atom(atom))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(response: &str) -> Response<'_> {
        parse(response.as_bytes()).unwrap()
    }

    #[test]
    fn tagged_answers_carry_their_code() {
        let Response::Tagged { tag, completion } =
            text("A7 OK [APPENDUID 38505 3955] Append completed\r\n")
        else {
            panic!("not tagged");
        };
        assert_eq!(tag, b"A7");
        assert_eq!(completion.status, Status::Ok);
        assert_eq!(
            completion.code,
            Some(Code::AppendUid {
                uid_validity: 38505,
                uids: std::iter::once(3955..=3955).collect()
            })
        );
        assert_eq!(completion.text, "Append completed");

        let Response::Tagged { completion, .. } = text("A8 NO [TRYCREATE] No such mailbox\r\n")
        else {
            panic!("not tagged");
        };
        assert_eq!(completion.status, Status::No);
        assert_eq!(completion.code, Some(Code::Other("TRYCREATE".to_owned())));
    }

    #[test]
    fn multiappend_reports_a_uid_set() {
        let Response::Tagged { completion, .. } =
            text("A9 OK [APPENDUID 38505 304,319:320] Append completed\r\n")
        else {
            panic!("not tagged");
        };
        assert_eq!(
            completion.code,
            Some(Code::AppendUid {
                uid_validity: 38505,
                uids: vec![304..=304, 319..=320]
            })
        );
    }

    #[test]
    fn quota_roots_list_every_root_of_a_mailbox() {
        let Response::QuotaRoot(roots) = text("* QUOTAROOT INBOX \"\" \"user\"\r\n") else {
            panic!("not a quota root");
        };
        assert_eq!(roots, ["", "user"]);

        let Response::QuotaRoot(roots) = text("* QUOTAROOT \"Sent\"\r\n") else {
            panic!("not a quota root");
        };
        assert!(roots.is_empty());
    }

    #[test]
    fn a_status_item_that_is_nil_is_left_out() {
        let Response::Status(data) =
            text("* STATUS \"Work\" (MESSAGES 3 APPENDLIMIT NIL SIZE 90)\r\n")
        else {
            panic!("not a status");
        };
        assert_eq!(data.get("MESSAGES"), Some(3));
        assert_eq!(data.get("APPENDLIMIT"), None);
        assert_eq!(data.get("SIZE"), Some(90));
    }

    #[test]
    fn fetch_preview_is_text_or_nil() {
        let Response::Fetch(fetch) = text("* 4 FETCH (UID 9 PREVIEW \"Hello there\")\r\n") else {
            panic!("not a fetch");
        };
        assert_eq!(fetch.preview.as_deref(), Some("Hello there"));
        let Response::Fetch(fetch) = text("* 4 FETCH (UID 9 PREVIEW NIL)\r\n") else {
            panic!("not a fetch");
        };
        assert_eq!(fetch.preview, None);
    }

    #[test]
    fn copyuid_and_modified_hold_uid_sets() {
        let Response::State(state) = text("* OK [COPYUID 4 101:103,110 7:9,12] Copied\r\n") else {
            panic!("not a state");
        };
        assert_eq!(
            state.code,
            Some(Code::CopyUid {
                uid_validity: 4,
                from: vec![101..=103, 110..=110],
                to: vec![7..=9, 12..=12],
            })
        );
        let Response::Tagged { completion, .. } =
            text("A1 OK [MODIFIED 7,9:10] Conditional STORE failed\r\n")
        else {
            panic!("not tagged");
        };
        assert_eq!(completion.code, Some(Code::Modified(vec![7..=7, 9..=10])));
    }

    #[test]
    fn untagged_numbers() {
        assert!(matches!(text("* 23 EXISTS\r\n"), Response::Exists(23)));
        assert!(matches!(text("* 4 EXPUNGE\r\n"), Response::Expunge));
        assert_eq!(
            numeric(b"* 12 EXISTS\r\n"),
            Some((12, b"EXISTS".as_slice()))
        );
        assert_eq!(numeric(b"* OK hi\r\n"), None);
    }

    #[test]
    fn uidfetch_numbers_the_message_by_uid() {
        let Response::Fetch(fetch) = text("* 25996 UIDFETCH (FLAGS (\\Seen) MODSEQ (7))\r\n")
        else {
            panic!("not a fetch");
        };
        assert_eq!(fetch.uid, Some(25996));
        assert_eq!(fetch.flags, Some(vec!["\\Seen".to_owned()]));
        assert_eq!(fetch.mod_seq, Some(7));
        // The redundant `UID` item says the same.
        let Response::Fetch(fetch) = text("* 26311 UIDFETCH (FLAGS () UID 26311)\r\n") else {
            panic!("not a fetch");
        };
        assert_eq!(fetch.uid, Some(26311));
        assert_eq!(
            numeric(b"* 26311 UIDFETCH (FLAGS ())\r\n"),
            Some((26311, b"UIDFETCH".as_slice()))
        );
    }

    #[test]
    fn fetch_items_with_a_literal() {
        let response = "* 3 FETCH (UID 103 FLAGS (\\Seen $Junk) INTERNALDATE \" 7-Feb-2024 \
21:52:25 +0100\" RFC822.SIZE 2048 MODSEQ (9001) BODY[HEADER.FIELDS (DATE FROM)] {11}\r\n\
Date: x\r\n\r\n)\r\n";
        let Response::Fetch(fetch) = text(response) else {
            panic!("not a fetch");
        };
        assert_eq!(fetch.uid, Some(103));
        assert_eq!(
            fetch.flags,
            Some(vec!["\\Seen".to_owned(), "$Junk".to_owned()])
        );
        assert_eq!(fetch.internal_date, Some(1_707_339_145));
        assert_eq!(fetch.size, Some(2048));
        assert_eq!(fetch.mod_seq, Some(9001));
        let (section, data) = fetch.body.first().unwrap();
        assert_eq!(section, "HEADER.FIELDS (DATE FROM)");
        assert_eq!(data.as_deref(), Some(b"Date: x\r\n\r\n".as_slice()));
    }

    #[test]
    fn binary_and_body_sections_are_told_apart() {
        let response = "* 1 FETCH (UID 5 BINARY[1] {3}\r\nabc BODY[2.1]<0> \"hi\" BODY[3] NIL)\r\n";
        let Response::Fetch(fetch) = text(response) else {
            panic!("not a fetch");
        };
        assert_eq!(fetch.binary.first().unwrap().0, "1");
        assert_eq!(fetch.body.first().unwrap().0, "2.1");
        assert_eq!(fetch.body[1], ("3".to_owned(), None));
    }

    #[test]
    fn gmail_items() {
        let response = "* 1 FETCH (UID 5 X-GM-THRID 1278455344230334865 X-GM-LABELS (\\Inbox \
\"My Label\" \"\") X-GM-MSGID 99)\r\n";
        let Response::Fetch(fetch) = text(response) else {
            panic!("not a fetch");
        };
        assert_eq!(fetch.gmail_thread, Some(1_278_455_344_230_334_865));
        assert_eq!(
            fetch.gmail_labels,
            Some(vec![
                "\\Inbox".to_owned(),
                "My Label".to_owned(),
                String::new()
            ])
        );
    }

    #[test]
    fn body_structure_gets_section_numbers() {
        let response = "* 1 FETCH (UID 5 BODYSTRUCTURE ((\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \
\"quoted-printable\" 120 4 NIL NIL NIL)(\"application\" \"pdf\" (\"name\" \"a.pdf\") \"<c1>\" NIL \
\"base64\" 4096 NIL (\"attachment\" (\"filename\" \"a.pdf\")) NIL)(\"message\" \"rfc822\" NIL NIL NIL \
\"7bit\" 900 (NIL NIL NIL NIL NIL NIL NIL NIL NIL NIL) ((\"text\" \"plain\" NIL NIL NIL \"7bit\" 10 1 NIL \
NIL NIL)(\"text\" \"html\" NIL NIL NIL \"7bit\" 20 1 NIL NIL NIL) \"alternative\") 30 NIL NIL NIL) \
\"mixed\" (\"boundary\" \"x\") NIL NIL))\r\n";
        let Response::Fetch(fetch) = text(response) else {
            panic!("not a fetch");
        };
        let root = fetch.structure.unwrap();
        assert_eq!(root.mime_type, "multipart/mixed");
        assert_eq!(root.section, "");
        let sections: Vec<(&str, &str)> = root
            .parts
            .iter()
            .map(|part| (part.section.as_str(), part.mime_type.as_str()))
            .collect();
        assert_eq!(
            sections,
            [
                ("1", "text/plain"),
                ("2", "application/pdf"),
                ("3", "message/rfc822")
            ]
        );
        let pdf = &root.parts[1];
        assert_eq!(pdf.encoding, PartEncoding::Base64);
        assert_eq!(pdf.size, 4096);
        assert_eq!(pdf.content_id.as_deref(), Some("c1"));
        assert_eq!(pdf.disposition.as_ref().unwrap().kind, "attachment");
        assert_eq!(pdf.param("filename"), Some("a.pdf"));
        assert_eq!(
            root.parts.first().unwrap().encoding,
            PartEncoding::QuotedPrintable
        );

        // The multipart inside the forwarded message numbers its children
        // under the message's own number.
        let forwarded = &root.parts[2];
        let inner = forwarded.parts.first().unwrap();
        assert_eq!(inner.mime_type, "multipart/alternative");
        let inner_sections: Vec<&str> = inner.parts.iter().map(|p| p.section.as_str()).collect();
        assert_eq!(inner_sections, ["3.1", "3.2"]);
    }

    #[test]
    fn a_single_part_message_is_section_one() {
        let response = "* 1 FETCH (BODYSTRUCTURE (\"text\" \"plain\" (\"charset\" \"us-ascii\") NIL NIL \
\"7bit\" 5 1))\r\n";
        let Response::Fetch(fetch) = text(response) else {
            panic!("not a fetch");
        };
        let part = fetch.structure.unwrap();
        assert_eq!(part.section, "1");
        assert_eq!(part.mime_type, "text/plain");
    }

    #[test]
    fn list_entries_status_and_namespace() {
        let Response::List(entry) =
            text("* LIST (\\HasNoChildren \\Sent) \"/\" \"Sent Items\"\r\n")
        else {
            panic!("not a list");
        };
        assert_eq!(entry.name, "Sent Items");
        assert_eq!(entry.delimiter, Some('/'));
        assert!(entry.has("\\sent"));

        let Response::List(flat) = text("* LSUB () NIL INBOX\r\n") else {
            panic!("not a list");
        };
        assert!(flat.lsub);
        assert_eq!(flat.delimiter, None);

        let Response::List(extended) =
            text("* LIST (\\Subscribed) \".\" foo (\"CHILDINFO\" (\"SUBSCRIBED\"))\r\n")
        else {
            panic!("not a list");
        };
        assert_eq!(extended.name, "foo");

        let Response::Status(status) =
            text("* STATUS \"A \\\"b\\\"\" (MESSAGES 3 UIDNEXT 4 HIGHESTMODSEQ 77)\r\n")
        else {
            panic!("not a status");
        };
        assert_eq!(status.mailbox, "A \"b\"");
        assert_eq!(status.get("MESSAGES"), Some(3));
        assert_eq!(status.get("HIGHESTMODSEQ"), Some(77));
        assert_eq!(status.get("UNSEEN"), None);

        let Response::Namespace(namespaces) =
            text("* NAMESPACE ((\"INBOX.\" \".\")) ((\"user.\" \".\")) NIL\r\n")
        else {
            panic!("not a namespace");
        };
        assert_eq!(namespaces.personal.first().unwrap().prefix, "INBOX.");
        assert_eq!(namespaces.other_users.first().unwrap().delimiter, Some('.'));
        assert!(namespaces.shared.is_empty());
    }

    #[test]
    fn search_esearch_vanished_quota() {
        let Response::Search(found) = text("* SEARCH 2 84 882 (MODSEQ 917162500)\r\n") else {
            panic!("not a search");
        };
        assert_eq!(found, [2, 84, 882]);

        let Response::Esearch(data) =
            text("* ESEARCH (TAG \"A282\") UID MIN 2 MAX 882 COUNT 3 ALL 2,84:85,882 MODSEQ 5\r\n")
        else {
            panic!("not an esearch");
        };
        assert!(data.uid);
        assert_eq!(
            (data.min, data.max, data.count),
            (Some(2), Some(882), Some(3))
        );
        assert_eq!(data.all, [2..=2, 84..=85, 882..=882]);
        assert_eq!(data.mod_seq, Some(5));

        let Response::Vanished { earlier, uids } = text("* VANISHED (EARLIER) 41,43:116\r\n")
        else {
            panic!("not vanished");
        };
        assert!(earlier);
        assert_eq!(uids, [41..=41, 43..=116]);
        let Response::Vanished { earlier, .. } = text("* VANISHED 405\r\n") else {
            panic!("not vanished");
        };
        assert!(!earlier);

        let Response::Quota { root, resources } =
            text("* QUOTA \"\" (STORAGE 10 512 MESSAGE 3 100)\r\n")
        else {
            panic!("not a quota");
        };
        assert_eq!(root, "");
        assert_eq!(
            resources,
            [
                ("STORAGE".to_owned(), 10, 512),
                ("MESSAGE".to_owned(), 3, 100)
            ]
        );
    }

    #[test]
    fn unknown_answers_are_skipped_and_broken_ones_are_none() {
        assert!(matches!(text("* FLAGS (\\Seen)\r\n"), Response::Other));
        assert!(matches!(text("* 5 FROBNICATE\r\n"), Response::Other));
        assert!(parse(b"* 1 FETCH (UID \r\n").is_none());
        assert!(parse(b"A1 MAYBE what\r\n").is_none());
        // A list nested beyond reason is refused, not recursed into.
        let deep = format!("* 1 FETCH (X {}{})\r\n", "(".repeat(100), ")".repeat(100));
        assert!(parse(deep.as_bytes()).is_none());
    }

    #[test]
    fn a_structure_nested_too_deep_costs_only_the_structure() {
        for levels in [40, 100_000] {
            let answer = format!(
                "* 1 FETCH (UID 9 BODYSTRUCTURE {}\"a ) \\\" (\" {{3}}\r\n))( NIL{} \
RFC822.SIZE 77 FLAGS (\\Seen))\r\n",
                "(".repeat(levels),
                ")".repeat(levels)
            );
            let Response::Fetch(fetch) = text(&answer) else {
                panic!("not a FETCH");
            };
            assert_eq!(fetch.uid, Some(9));
            assert!(fetch.structure.is_none());
            assert_eq!(fetch.size, Some(77));
            assert_eq!(fetch.flags, Some(vec!["\\Seen".to_owned()]));
        }
        // One that never ends is still a broken answer.
        assert!(parse(b"* 1 FETCH (UID 9 BODYSTRUCTURE ((\"a\")\r\n").is_none());
    }

    #[test]
    fn keywords_may_hold_an_open_bracket_or_start_with_a_tilde() {
        let Response::Fetch(fetch) =
            text("* 3 FETCH (UID 9 FLAGS ([work ~later \\Seen) RFC822.SIZE 77)\r\n")
        else {
            panic!("not a FETCH");
        };
        assert_eq!(
            fetch.flags,
            Some(["[work", "~later", "\\Seen"].map(str::to_owned).into())
        );
        assert_eq!((fetch.uid, fetch.size), (Some(9), Some(77)));
    }
}
