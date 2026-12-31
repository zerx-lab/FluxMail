//! The mbox file format as mail programs write it, and the status headers
//! they keep in the messages.
//!
//! Writing follows mboxrd: a message starts with a `From <sender> <date>`
//! line, and every line of its text that is `From ` after any number of `>`
//! gets one more `>`, so a text line never reads as a separator. Reading
//! takes mboxrd and mboxo files alike: it removes one `>` from each line
//! that is `>`s and `From `. Lines end in LF in the file and in CRLF in the
//! messages the engine keeps.
//!
//! The flags of a message travel in its status headers: writing replaces
//! `Status`, `X-Status` and `X-Mozilla-Status` with ones that say what the
//! flags are now, all three alike so that mail programs which read any one
//! of them agree; reading takes the flags from whichever of them it finds.

use fluxmail_proto::{MessageFlags, MessageFormat};
use mail_builder::headers::date::Date;

use crate::Error;

/// The sender of a message whose address is unknown.
const NO_SENDER: &str = "MAILER-DAEMON";

/// The bits of `X-Mozilla-Status` that are flags the engine keeps.
const MOZILLA_READ: u32 = 0x0001;
const MOZILLA_ANSWERED: u32 = 0x0002;
const MOZILLA_FLAGGED: u32 = 0x0004;
const MOZILLA_FORWARDED: u32 = 0x1000;

/// A message read from a file: its bytes as the engine keeps them and the
/// flags the file's status headers give it.
pub(super) struct Imported {
    pub(super) raw: Vec<u8>,
    pub(super) flags: MessageFlags,
}

/// Appends `raw` to `out` as one mboxrd message sent by `sender` at `date`
/// (seconds since the Unix epoch), with the status headers of `flags` in
/// place of those it carries.
pub(super) fn write(
    out: &mut Vec<u8>,
    sender: Option<&str>,
    date: i64,
    flags: MessageFlags,
    raw: &[u8],
) {
    out.extend_from_slice(b"From ");
    out.extend_from_slice(token(sender).as_bytes());
    out.push(b' ');
    out.extend_from_slice(asctime(date).as_bytes());
    out.push(b'\n');
    write_status(out, flags);
    for line in lines_without_status(raw.strip_suffix(b"\n").unwrap_or(raw)) {
        if after_quotes(line).starts_with(b"From ") {
            out.push(b'>');
        }
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    // The blank line that ends the message.
    out.push(b'\n');
}

/// Whether both are the same message, whatever a file made of its line
/// ends, its last blank lines and its status headers.
pub(super) fn same_message(one: &[u8], other: &[u8]) -> bool {
    one == other
        || lines_without_status(one.trim_ascii_end())
            .eq(lines_without_status(other.trim_ascii_end()))
}

/// The lines of the message `text` without their ends, and without the
/// headers [`write_status`] writes.
fn lines_without_status(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut in_headers = true;
    let mut dropped = false;
    text.split(|byte| *byte == b'\n').filter_map(move |line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if in_headers {
            if line.is_empty() {
                in_headers = false;
                dropped = false;
            } else if !line.starts_with(b" ") && !line.starts_with(b"\t") {
                dropped = is_status_header(line);
            }
            // The rest of a header goes where its first line went.
        }
        (!dropped).then_some(line)
    })
}

/// The headers that say what `flags` are, as mail programs write them:
/// `Status` (`R`: read, `O`: not new), `X-Status` (`A`: answered, `F`:
/// flagged, `T`: draft) and `X-Mozilla-Status` (four hexadecimal digits).
fn write_status(out: &mut Vec<u8>, flags: MessageFlags) {
    out.extend_from_slice(if flags.seen {
        b"Status: RO\n"
    } else {
        b"Status: O\n"
    });
    let letters: Vec<u8> = [
        (flags.answered, b'A'),
        (flags.flagged, b'F'),
        (flags.draft, b'T'),
    ]
    .into_iter()
    .filter_map(|(set, letter)| set.then_some(letter))
    .collect();
    if !letters.is_empty() {
        out.extend_from_slice(b"X-Status: ");
        out.extend_from_slice(&letters);
        out.push(b'\n');
    }
    let bits = [
        (flags.seen, MOZILLA_READ),
        (flags.answered, MOZILLA_ANSWERED),
        (flags.flagged, MOZILLA_FLAGGED),
        (flags.forwarded, MOZILLA_FORWARDED),
    ]
    .into_iter()
    .filter_map(|(set, bit)| set.then_some(bit))
    .fold(0, |all, bit| all | bit);
    out.extend_from_slice(format!("X-Mozilla-Status: {bits:04X}\n").as_bytes());
}

/// Whether the header line starts one of the headers [`write_status`]
/// writes.
fn is_status_header(line: &[u8]) -> bool {
    let name = line
        .iter()
        .position(|byte| *byte == b':')
        .and_then(|colon| line.get(..colon))
        .unwrap_or_default()
        .trim_ascii();
    [&b"Status"[..], b"X-Status", b"X-Mozilla-Status"]
        .iter()
        .any(|status| name.eq_ignore_ascii_case(status))
}

/// The messages of an mbox file, in order. The first one tells whether the
/// file is mail at all. A later `From ` line starts a message only when a
/// mail field follows it: some writers leave such a line of a body unquoted.
pub(super) fn read(data: &[u8]) -> Result<Vec<Imported>, Error> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let mut messages: Vec<Vec<u8>> = Vec::new();
    let mut current: Option<Vec<u8>> = None;
    let mut after_blank = true;
    let mut rest = data;
    for line in data.split_inclusive(|byte| *byte == b'\n') {
        rest = rest.get(line.len()..).unwrap_or_default();
        let line = without_eol(line);
        if after_blank
            && MessageFormat::is_mbox_separator(line)
            && (current.is_none() || MessageFormat::names_mail_field(rest))
        {
            finish(&mut messages, current.replace(Vec::new()));
        } else if let Some(message) = current.as_mut() {
            push_line(message, unquote(line));
        } else if !line.is_empty() {
            return Err(Error::InvalidTransfer(
                "the file is not an mbox: it does not start with a `From ` line".to_owned(),
            ));
        }
        after_blank = line.is_empty();
    }
    finish(&mut messages, current);
    if messages
        .first()
        .is_some_and(|first| !MessageFormat::names_mail_field(first))
    {
        return Err(unrecognized());
    }
    for raw in &messages {
        check_size(raw)?;
    }
    Ok(messages.into_iter().map(imported).collect())
}

fn check_size(raw: &[u8]) -> Result<(), Error> {
    let size = u64::try_from(raw.len()).unwrap_or(u64::MAX);
    if size > super::MAX_IMPORT_MESSAGE {
        return Err(Error::TooLarge {
            size,
            limit: super::MAX_IMPORT_MESSAGE,
        });
    }
    Ok(())
}

/// Whether `raw`, a file of a Maildir, is taken for a message.
pub(super) fn is_member(raw: &[u8]) -> Result<bool, Error> {
    check_size(raw)?;
    Ok(MessageFormat::names_mail_field(raw))
}

/// A mislabeled document must not turn into an append to a mail server.
fn check_message(raw: &[u8]) -> Result<(), Error> {
    check_size(raw)?;
    if !MessageFormat::has_mail_headers(raw) {
        return Err(unrecognized());
    }
    Ok(())
}

fn unrecognized() -> Error {
    Error::InvalidTransfer("no recognizable mail headers".to_owned())
}

/// The one message of an eml file.
pub(super) fn read_eml(data: &[u8]) -> Result<Imported, Error> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    check_message(data)?;
    let mut raw = Vec::with_capacity(data.len().saturating_add(2));
    for line in data.split_inclusive(|byte| *byte == b'\n') {
        push_line(&mut raw, without_eol(line));
    }
    Ok(imported(raw))
}

/// `raw` with every line ended in CRLF, as a server takes a message.
pub(super) fn with_crlf(mut raw: Vec<u8>) -> Vec<u8> {
    if raw.starts_with(b"\xef\xbb\xbf") {
        raw.drain(..3);
    }
    let mut previous = 0;
    let bare = raw.iter().any(|&byte| {
        let bare = byte == b'\n' && previous != b'\r';
        previous = byte;
        bare
    });
    if !bare {
        return raw;
    }
    let mut lines = Vec::with_capacity(raw.len().saturating_add(raw.len() / 32));
    for line in raw.split_inclusive(|byte| *byte == b'\n') {
        push_line(&mut lines, without_eol(line));
    }
    lines
}

fn imported(raw: Vec<u8>) -> Imported {
    let flags = flags(&raw);
    Imported { raw, flags }
}

/// The flags the message's `Status` (`R`: read), `X-Status` (`A`: answered,
/// `F`: flagged, `T`: draft) and `X-Mozilla-Status` (a hexadecimal number of
/// bits) headers give it. `D` (deleted) is not kept: the person imports the
/// message to have it.
fn flags(raw: &[u8]) -> MessageFlags {
    let mut flags = MessageFlags::default();
    for line in raw.split(|byte| *byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line
            .iter()
            .position(|byte| *byte == b':')
            .and_then(|colon| Some((line.get(..colon)?, line.get(colon.checked_add(1)?..)?)))
        else {
            continue;
        };
        let value = value.trim_ascii();
        if name.eq_ignore_ascii_case(b"Status") {
            flags.seen |= value.contains(&b'R');
        } else if name.eq_ignore_ascii_case(b"X-Status") {
            flags.answered |= value.contains(&b'A');
            flags.flagged |= value.contains(&b'F');
            flags.draft |= value.contains(&b'T');
        } else if name.eq_ignore_ascii_case(b"X-Mozilla-Status")
            && let Some(bits) = std::str::from_utf8(value)
                .ok()
                .and_then(|text| u32::from_str_radix(text, 16).ok())
        {
            flags.seen |= bits & MOZILLA_READ != 0;
            flags.answered |= bits & MOZILLA_ANSWERED != 0;
            flags.flagged |= bits & MOZILLA_FLAGGED != 0;
            flags.forwarded |= bits & MOZILLA_FORWARDED != 0;
        }
    }
    flags
}

/// Keeps `done` as a message, without the blank line that ended it in the
/// file.
fn finish(messages: &mut Vec<Vec<u8>>, done: Option<Vec<u8>>) {
    let Some(mut message) = done else {
        return;
    };
    if message.ends_with(b"\r\n\r\n") {
        message.truncate(message.len().saturating_sub(2));
    }
    if !message.is_empty() {
        messages.push(message);
    }
}

/// `line` without its leading `>`s.
fn after_quotes(line: &[u8]) -> &[u8] {
    let quotes = line.iter().take_while(|byte| **byte == b'>').count();
    line.get(quotes..).unwrap_or_default()
}

/// `line` with the `>` mboxrd put before it removed, when it has one.
fn unquote(line: &[u8]) -> &[u8] {
    if line.starts_with(b">") && after_quotes(line).starts_with(b"From ") {
        line.get(1..).unwrap_or_default()
    } else {
        line
    }
}

fn without_eol(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn push_line(message: &mut Vec<u8>, line: &[u8]) {
    message.extend_from_slice(line);
    message.extend_from_slice(b"\r\n");
}

/// The sender as a `From ` line holds it: one word.
fn token(sender: Option<&str>) -> String {
    let word: String = sender
        .unwrap_or_default()
        .chars()
        .map(|ch| {
            if ch.is_whitespace() || ch.is_control() {
                '_'
            } else {
                ch
            }
        })
        .collect();
    if word.is_empty() {
        NO_SENDER.to_owned()
    } else {
        word
    }
}

/// `date` as C's `asctime` writes it, in UTC: `Thu Dec  3 12:00:00 2026`.
fn asctime(date: i64) -> String {
    let rfc822 = Date::new(date).to_rfc822();
    let mut parts = rfc822.split_whitespace();
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some(weekday), Some(day), Some(month), Some(year), Some(time)) => {
            format!(
                "{} {month} {day:>2} {time} {year}",
                weekday.trim_end_matches(',')
            )
        }
        _ => "Thu Jan  1 00:00:00 1970".to_owned(),
    }
}
