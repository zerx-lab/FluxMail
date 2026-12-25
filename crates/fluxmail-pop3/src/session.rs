//! The transaction state (RFC 1939): listing, downloading and deleting.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;

use fluxmail_engine::{Interrupt, PopEntry, PopFeatures, PopSession, RemoteError, RemoteErrorKind};

use crate::error::{from_io, no_connection, protocol, unsupported};
use crate::transport::Link;
use crate::wire::{Conn, MAX_LISTING, MAX_MESSAGE};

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
        let entries = self.guard(|conn, features| {
            let (uidl, sizes) = if features.pipelining {
                conn.write(b"UIDL\r\nLIST\r\n")?;
                let uidl = listing(conn);
                // Unless the connection is gone, the second answer is on its
                // way even when the first is a refusal: it must be read to
                // keep the replies in step.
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
                (uidl?, sizes?)
            } else {
                conn.send("UIDL")?;
                let uidl = listing(conn)?;
                conn.send("LIST")?;
                (uidl, listing(conn)?)
            };
            merge(&uidl, &sizes)
        })?;
        self.sizes = entries
            .iter()
            .map(|entry| {
                let size = usize::try_from(entry.size).unwrap_or(usize::MAX);
                (entry.number, size)
            })
            .collect();
        Ok(entries)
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
        self.guard(|conn, _| {
            if listed.is_some_and(|size| size > MAX_MESSAGE) {
                return Err(protocol(format!(
                    "message {number} is longer than {MAX_MESSAGE} octets"
                )));
            }
            conn.send(&format!("RETR {number}"))?;
            let text = conn.ok(false)?;
            conn.message(announced_size(&text).or(listed), MAX_MESSAGE)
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

/// Pairs the `UIDL` answer with the `LIST` answer by message number.
fn merge(uidl: &[u8], sizes: &[u8]) -> Result<Vec<PopEntry>, RemoteError> {
    let mut sizes: Vec<(u32, u32)> = lines(sizes, "LIST")
        .map(|line| {
            let (number, size) = line?;
            let size = size.parse().map_err(|_| {
                protocol(format!(
                    "LIST gives a bad size for message {number}: {size:?}"
                ))
            })?;
            Ok((number, size))
        })
        .collect::<Result<_, RemoteError>>()?;
    let mut entries = Vec::with_capacity(sizes.len());
    for line in lines(uidl, "UIDL") {
        let (number, uid) = line?;
        if uid.len() > 70 || !uid.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(protocol(format!(
                "UIDL gives a bad unique-id for message {number}"
            )));
        }
        entries.push(PopEntry {
            number,
            uid: uid.to_owned(),
            size: 0,
        });
    }
    // The two listings need not use the same order. Sort each by message
    // number; the common case of an already sorted listing is linear.
    entries.sort_unstable_by_key(|entry| entry.number);
    sizes.sort_unstable_by_key(|(number, _)| *number);
    let mismatch = || protocol("the server's UIDL and LIST answers do not match");
    if entries.len() != sizes.len() {
        return Err(mismatch());
    }
    let mut previous = 0;
    for (entry, (number, size)) in entries.iter_mut().zip(sizes) {
        if entry.number != number || number == previous {
            return Err(mismatch());
        }
        entry.size = size;
        previous = number;
    }
    Ok(entries)
}

/// The `number value` lines of a `UIDL` or `LIST` answer. After the size,
/// a `LIST` line may go on with more about the message (RFC 1939 section 5),
/// which is skipped.
fn lines<'a>(
    body: &'a [u8],
    command: &'static str,
) -> impl Iterator<Item = Result<(u32, &'a str), RemoteError>> {
    body.split(|byte| *byte == b'\n')
        .filter(|line| !line.trim_ascii().is_empty())
        .map(move |line| {
            let text = std::str::from_utf8(line)
                .map_err(|_| protocol(format!("{command} answered with text that is not UTF-8")))?;
            let mut words = text.split_ascii_whitespace();
            let number = words
                .next()
                .and_then(|word| word.parse::<u32>().ok())
                .filter(|number| *number > 0);
            let value = words.next();
            let whole = command == "LIST" || words.next().is_none();
            match (number, value) {
                (Some(number), Some(value)) if whole => Ok((number, value)),
                _ => Err(protocol(format!(
                    "{command} answered with a bad line: {text:?}"
                ))),
            }
        })
}
