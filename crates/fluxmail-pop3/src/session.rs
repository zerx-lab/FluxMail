//! The transaction state (RFC 1939): listing, downloading and deleting.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;

use fluxmail_engine::{Interrupt, PopEntry, PopFeatures, PopSession, RemoteError, RemoteErrorKind};

use crate::error::{from_io, no_connection, protocol, unsupported};
use crate::transport::Link;
use crate::wire::{Conn, MAX_LISTING, MAX_MESSAGE, Reply};

/// How many commands go out before their answers are read. A batch must fit
/// in the socket's send buffer: if the server stops reading while it waits
/// for us to read, a larger one would deadlock both sides. 128 short commands
/// are about 2 KiB.
const WINDOW: usize = 128;

/// What a `TOP` answer is expected to weigh, for the buffer.
const HEADER_HINT: usize = 4096;

/// A signed-in POP3 connection.
pub(crate) struct Pop3Session {
    conn: Conn,
    link: Arc<Link>,
    features: PopFeatures,
    /// The LIST sizes by message number. One beyond the retrieval limit is
    /// refused before issuing RETR, so a message that cannot fit does not
    /// end this session.
    sizes: HashMap<u32, usize>,
    /// Whether the last listing left a message out for want of a usable
    /// unique-id.
    partial: bool,
    /// The session has ended or can no longer be trusted: a call fails at
    /// once.
    closed: bool,
}

impl Pop3Session {
    pub(crate) fn new(conn: Conn, link: Arc<Link>, features: PopFeatures) -> Self {
        Self {
            conn,
            link,
            features,
            sizes: HashMap::new(),
            partial: false,
            closed: false,
        }
    }

    /// Runs one operation. A lost connection or an answer that broke the
    /// framing ends the session; an `-ERR` does not.
    fn guard<T>(
        &mut self,
        operation: impl FnOnce(&mut Conn, PopFeatures) -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        if self.closed {
            return Err(no_connection("the POP3 session has ended"));
        }
        let result = operation(&mut self.conn, self.features);
        if self.conn.desynced()
            || result
                .as_ref()
                .is_err_and(|error| error.kind == RemoteErrorKind::Unreachable)
        {
            self.closed = true;
        }
        result
    }
}

impl PopSession for Pop3Session {
    fn features(&self) -> PopFeatures {
        self.features
    }

    fn list(&mut self) -> Result<Vec<PopEntry>, RemoteError> {
        let (entries, partial) = self.guard(|conn, features| {
            let (uidl, sizes) = conn.patiently(|conn| {
                if features.pipelining {
                    conn.write(b"UIDL\r\nLIST\r\n")?;
                    let uidl = listing(conn);
                    // Unless the connection is gone, the second answer is on
                    // its way even when the first is a refusal: it must be
                    // read to keep the replies in step.
                    if let Err(error) = &uidl
                        && broken(conn, error)
                    {
                        return Err(error.clone());
                    }
                    let sizes = listing(conn);
                    if let Err(error) = &sizes
                        && broken(conn, error)
                    {
                        return Err(error.clone());
                    }
                    Ok((uidl?, sizes?))
                } else {
                    conn.send("UIDL")?;
                    let uidl = listing(conn)?;
                    conn.send("LIST")?;
                    Ok((uidl, listing(conn)?))
                }
            })?;
            merge(&uidl, &sizes)
        })?;
        self.partial = partial;
        self.sizes = entries
            .iter()
            .map(|entry| {
                let size = usize::try_from(entry.size).unwrap_or(usize::MAX);
                (entry.number, size)
            })
            .collect();
        Ok(entries)
    }

    fn listing_is_partial(&self) -> bool {
        self.partial
    }

    fn headers(&mut self, numbers: &[u32]) -> Result<Vec<(u32, Vec<u8>)>, RemoteError> {
        self.guard(|conn, features| {
            if !features.top {
                return Err(unsupported("the server does not support TOP"));
            }
            batch(
                conn,
                features.pipelining,
                numbers,
                "TOP",
                " 0",
                |conn, number| {
                    conn.ok(false)?;
                    Ok((number, conn.body(HEADER_HINT, MAX_MESSAGE)?))
                },
            )
        })
    }

    fn retrieve(&mut self, number: u32) -> Result<Vec<u8>, RemoteError> {
        let listed = self.sizes.get(&number).copied().filter(|size| *size > 0);
        let result = self.guard(|conn, _| {
            if listed.is_some_and(|size| size > MAX_MESSAGE) {
                return Err(protocol(format!(
                    "message {number} is longer than {MAX_MESSAGE} octets"
                )));
            }
            conn.send(&format!("RETR {number}"))?;
            match conn.reply()? {
                Reply::Ok(text) => conn.message(announced_size(&text).or(listed), MAX_MESSAGE),
                // Whatever its response code says, the refusal is of this
                // message: the session goes on with the others.
                Reply::Err(text) => Err(protocol(format!(
                    "the server refused message {number}: -ERR {text}"
                ))),
                Reply::Continue(_) => {
                    Err(conn.violation("the server asked for more where it should have answered"))
                }
            }
        });
        // A message that breaks the framing takes the connection with it,
        // as one that drops it does.
        result.map_err(|error| {
            if self.conn.desynced() {
                no_connection(error.message)
            } else {
                error
            }
        })
    }

    fn delete(&mut self, numbers: &[u32]) -> Result<(), RemoteError> {
        let result = self.guard(|conn, features| {
            batch(conn, features.pipelining, numbers, "DELE", "", |conn, _| {
                conn.ok(false).map(drop)
            })
            .map(drop)
        });
        if result.is_err() && !self.closed {
            // The server accepted some of the DELEs before it refused one.
            // QUIT would remove those: take every mark back (`RSET`, RFC
            // 1939). A server that fails even that cannot be trusted to
            // keep the messages, so the session ends without a QUIT.
            let reset = self.guard(|conn, _| {
                conn.send("RSET")?;
                conn.ok(false).map(drop)
            });
            if reset.is_err() {
                self.closed = true;
            }
        }
        result
    }

    fn quit(&mut self) -> Result<(), RemoteError> {
        let result = self.guard(|conn, _| {
            conn.send("QUIT")?;
            conn.ok(false).map(drop)
        });
        // Whatever the answer, the server ends the session.
        self.closed = true;
        result
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        Some(Arc::clone(&self.link) as Arc<dyn Interrupt>)
    }
}

/// The size in the answer to a `RETR`, `+OK 1234 octets`. A number without
/// its unit can be the message's own.
fn announced_size(text: &str) -> Option<usize> {
    let mut words = text.split_ascii_whitespace();
    let size = words.next()?.parse::<usize>().ok()?;
    let unit = words.next()?;
    ["octets", "bytes"]
        .iter()
        .any(|known| size > 0 && unit.eq_ignore_ascii_case(known))
        .then_some(size)
}

/// Whether `error` leaves nothing more to read from the connection.
fn broken(conn: &Conn, error: &RemoteError) -> bool {
    conn.desynced() || error.kind == RemoteErrorKind::Unreachable
}

/// A `+OK` and the lines up to the lone `.`.
fn listing(conn: &mut Conn) -> Result<Vec<u8>, RemoteError> {
    conn.ok(false)?;
    conn.body(0, MAX_LISTING)
}

/// Sends `verb number suffix` for each number and reads one answer with
/// `read` for each, in order. With `pipelining`, up to [`WINDOW`] commands
/// go out in one write before their answers are read. After a refusal the
/// answers already on their way are read to keep the replies in step, no
/// further command is sent, and the first refusal is the error.
fn batch<T>(
    conn: &mut Conn,
    pipelining: bool,
    numbers: &[u32],
    verb: &str,
    suffix: &str,
    mut read: impl FnMut(&mut Conn, u32) -> Result<T, RemoteError>,
) -> Result<Vec<T>, RemoteError> {
    let mut results = Vec::with_capacity(numbers.len());
    let mut refusal = None;
    for chunk in numbers.chunks(if pipelining { WINDOW } else { 1 }) {
        let mut commands = Vec::with_capacity(chunk.len() * 20);
        for number in chunk {
            write!(commands, "{verb} {number}{suffix}\r\n").map_err(|error| from_io(&error))?;
        }
        conn.write(&commands)?;
        for number in chunk {
            match read(conn, *number) {
                Ok(result) => results.push(result),
                Err(error) if broken(conn, &error) => return Err(error),
                Err(error) => {
                    refusal.get_or_insert(error);
                }
            }
        }
        if refusal.is_some() {
            break;
        }
    }
    match refusal {
        Some(error) => Err(error),
        None => Ok(results),
    }
}

/// Pairs the `UIDL` answer with the `LIST` answer by message number. A
/// message without a usable unique-id cannot be told from the others across
/// sessions: it is left out and logged, and the second value says that one
/// was. An answer with no usable id at all is an error.
fn merge(uidl: &[u8], sizes: &[u8]) -> Result<(Vec<PopEntry>, bool), RemoteError> {
    // A size that cannot be read is one that is not known.
    let mut sizes: HashMap<u32, u32> = lines(sizes)
        .filter_map(|(number, size)| {
            // More about the message may follow (RFC 1939 section 5).
            let size = size.and_then(|value| value.split_ascii_whitespace().next());
            let size = size.and_then(|size| size.parse().ok()).unwrap_or(0);
            Some((number?, size))
        })
        .collect();
    let mut partial = false;
    let mut listed = Vec::with_capacity(sizes.len());
    for (number, uid) in lines(uidl) {
        match (number, uid.and_then(unique_id)) {
            (Some(number), Some(uid)) => listed.push((number, uid)),
            _ => {
                log::warn!("UIDL gives no usable unique-id for message {number:?}");
                partial = true;
            }
        }
    }
    // The answers need not use the same order; the common case of an already
    // sorted one is linear.
    listed.sort_unstable();
    listed.dedup();
    let mut entries = Vec::with_capacity(listed.len());
    for group in listed.chunk_by(|one, other| one.0 == other.0) {
        // Two ids for one number: which of them is the message is anyone's
        // guess, and a wrong one could have another deleted.
        if let [(number, uid)] = group {
            entries.push(PopEntry {
                number: *number,
                uid: uid.clone().into_owned(),
                size: sizes.remove(number).unwrap_or(0),
            });
        } else if let Some((number, _)) = group.first() {
            log::warn!("UIDL gives message {number} several unique-ids");
            sizes.remove(number);
            partial = true;
        }
    }
    if !sizes.is_empty() {
        log::warn!("UIDL leaves out {} of the messages LIST names", sizes.len());
        partial = true;
    }
    if partial && entries.is_empty() {
        return Err(protocol("UIDL gives no usable unique-id for any message"));
    }
    Ok((entries, partial))
}

/// The `number value` lines of a `UIDL` or `LIST` answer, each part `None`
/// where it cannot be read. The value is all that follows the number.
fn lines(body: &[u8]) -> impl Iterator<Item = (Option<u32>, Option<&str>)> {
    body.split(|byte| *byte == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut parts = line
                .splitn(2, u8::is_ascii_whitespace)
                .map(|part| std::str::from_utf8(part).ok());
            let number = parts
                .next()
                .flatten()
                .and_then(|word| word.parse::<u32>().ok())
                .filter(|number| *number > 0);
            (number, parts.next().flatten())
        })
}

/// The unique-id a `UIDL` line gives as `value`; `None` when it is unusable.
/// RFC 1939 has 1 to 70 printable characters and nothing after them. Some
/// servers make longer ones, which serve just as well, and an id with spaces
/// in it is taken whole: its first word alone could be that of another
/// message too, which would then be deleted without having been downloaded.
/// The engine ends an id at a space, so tabs take their place.
fn unique_id(value: &str) -> Option<Cow<'_, str>> {
    let value = value.trim_ascii();
    let mut words = value.split_ascii_whitespace();
    if value.is_empty() || !words.all(|word| word.bytes().all(|byte| byte.is_ascii_graphic())) {
        return None;
    }
    Some(if value.bytes().any(|byte| byte.is_ascii_whitespace()) {
        let words: Vec<&str> = value.split_ascii_whitespace().collect();
        Cow::Owned(words.join("\t"))
    } else {
        Cow::Borrowed(value)
    })
}
