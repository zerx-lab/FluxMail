//! The POP3 dialogue on the wire (RFC 1939): status lines, and multi-line
//! responses read straight into one buffer with the dot-stuffing removed on
//! the way.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{RemoteError, sasl};
use fluxmail_net::{TlsConfig, Transport};

use crate::capa::Capabilities;
use crate::error::{Announced, from_connect, from_err, from_io, no_connection, protocol};
use crate::transport::Link;

/// The longest status line accepted. RFC 1939 allows 512 octets; whoever
/// sits on the wire before sign-in is not trusted, so the line may not
/// grow without limit.
const MAX_LINE: u64 = 8 * 1024;

/// The size of the read buffer: a TLS record is 16 KiB at most, so a few of
/// them arrive per `read` of the socket.
const BUFFER: usize = 64 * 1024;

/// The most a `UIDL` or `LIST` answer may hold.
pub(crate) const MAX_LISTING: usize = 64 * 1024 * 1024;

/// How long to wait for a `UIDL` or `LIST` answer: a server with hundreds of
/// thousands of messages is minutes in putting one together.
const LISTING_WAIT: Duration = Duration::from_secs(5 * 60);

/// The most a single message may hold.
pub(crate) const MAX_MESSAGE: usize = 256 * 1024 * 1024;

/// The most memory reserved up front for a response on the server's word
/// for its size.
const RESERVE_MAX: usize = 32 * 1024 * 1024;

/// A status line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// `+OK text`
    Ok(String),
    /// `-ERR text`
    Err(String),
    /// `+ text`: the server waits for more of a SASL exchange (RFC 5034).
    Continue(String),
}

/// A connection with a read buffer, speaking POP3.
pub(crate) struct Conn {
    reader: BufReader<Transport>,
    link: Arc<Link>,
    /// The line being read, kept to reuse its allocation.
    line: Vec<u8>,
    /// Whether the last status line ended in CRLF, as RFC 1939 asks: only
    /// then does a bare LF belong to the content of the lines that follow.
    crlf: bool,
    /// Set when the server broke the framing: replies can no longer be
    /// matched with commands, so the session is over.
    desynced: bool,
    /// What the server announced that its refusals are read by.
    announced: Announced,
}

impl Conn {
    pub(crate) fn new(stream: Transport, link: Arc<Link>) -> Self {
        Self {
            reader: BufReader::with_capacity(BUFFER, stream),
            link,
            line: Vec::new(),
            crlf: true,
            desynced: false,
            announced: Announced::default(),
        }
    }

    /// Remembers what `capabilities` say about the errors that follow. A
    /// `LOGIN-DELAY` stays known when a later answer leaves it out.
    pub(crate) fn note_capabilities(&mut self, capabilities: &Capabilities) {
        self.announced = Announced {
            login_delay: capabilities.login_delay.or(self.announced.login_delay),
            auth_codes: capabilities.auth_codes,
        };
    }

    /// The `-ERR` text as the error `login` and its response code say.
    pub(crate) fn refusal(&self, text: &str, login: bool) -> RemoteError {
        from_err(text, login, self.announced)
    }

    /// Whether the server broke the framing of its answers.
    pub(crate) fn desynced(&self) -> bool {
        self.desynced
    }

    /// What protects the connection, for choosing how to sign in: whether it
    /// is encrypted, and whether a `-PLUS` mechanism has a channel to bind
    /// to (once the handshake has run).
    pub(crate) fn protection(&self) -> sasl::Protection {
        let transport = self.reader.get_ref();
        sasl::Protection {
            encrypted: transport.is_encrypted(),
            channel_binding: transport.channel_binding().is_some(),
        }
    }

    /// What a `-PLUS` mechanism binds to.
    pub(crate) fn channel_binding(&self) -> Option<sasl::ChannelBinding> {
        let binding = self.reader.get_ref().channel_binding()?;
        Some(sasl::ChannelBinding {
            kind: binding.kind,
            data: binding.data,
        })
    }

    /// Upgrades after STLS, refusing any plaintext sent ahead of TLS.
    pub(crate) fn start_tls(&mut self, config: &TlsConfig, host: &str) -> Result<(), RemoteError> {
        if !self.reader.buffer().is_empty() {
            return Err(protocol("the server sent data ahead of the TLS handshake"));
        }
        self.reader
            .get_mut()
            .start_tls(config, host)
            .map_err(from_connect)
    }

    /// An error for a server that broke the rules; the session is over.
    pub(crate) fn violation(&mut self, message: impl Into<String>) -> RemoteError {
        self.desynced = true;
        protocol(message)
    }

    /// Gives up on an exchange in the middle: what the server says next
    /// answers no command of ours, so the session is over.
    pub(crate) fn abandon(&mut self, error: RemoteError) -> RemoteError {
        self.desynced = true;
        error
    }

    /// Runs `listing` with [`LISTING_WAIT`] for each read, unless the usual
    /// wait is longer.
    pub(crate) fn patiently<T>(
        &mut self,
        listing: impl FnOnce(&mut Self) -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        let socket = self.reader.get_ref().socket();
        let usual = socket.read_timeout().map_err(|error| self.lost(&error))?;
        socket
            .set_read_timeout(usual.map(|usual| usual.max(LISTING_WAIT)))
            .map_err(|error| self.lost(&error))?;
        let listed = listing(self);
        let restored = self.reader.get_ref().socket().set_read_timeout(usual);
        let listed = listed?;
        restored.map_err(|error| self.lost(&error))?;
        Ok(listed)
    }

    /// Sends one command line.
    pub(crate) fn send(&mut self, command: &str) -> Result<(), RemoteError> {
        let mut line = Vec::with_capacity(command.len() + 2);
        line.extend_from_slice(command.as_bytes());
        line.extend_from_slice(b"\r\n");
        self.write(&line)
    }

    /// Sends `bytes`, whole command lines, in one write: a pipelined batch
    /// leaves in as few packets as it fits.
    pub(crate) fn write(&mut self, bytes: &[u8]) -> Result<(), RemoteError> {
        let stream = self.reader.get_mut();
        let result = stream.write_all(bytes).and_then(|()| stream.flush());
        result.map_err(|error| self.lost(&error))
    }

    /// Reads one status line.
    pub(crate) fn reply(&mut self) -> Result<Reply, RemoteError> {
        self.line.clear();
        let read = Read::take(&mut self.reader, MAX_LINE).read_until(b'\n', &mut self.line);
        let read = read.map_err(|error| self.lost(&error))?;
        if read == 0 {
            return Err(self.closed());
        }
        let Some(line) = self.line.strip_suffix(b"\n") else {
            return Err(if u64::try_from(read).is_ok_and(|read| read >= MAX_LINE) {
                self.violation("the server sent an over-long status line")
            } else {
                self.closed()
            });
        };
        self.crlf = line.ends_with(b"\r");
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        match parse_reply(line) {
            Some(reply) => Ok(reply),
            None => {
                let shown = String::from_utf8_lossy(line).into_owned();
                Err(self.violation(format!("the server sent an unexpected line: {shown:?}")))
            }
        }
    }

    /// Reads a status line that must be `+OK`, and returns its text. An
    /// `-ERR` becomes the error `login` and its response code say.
    pub(crate) fn ok(&mut self, login: bool) -> Result<String, RemoteError> {
        match self.reply()? {
            Reply::Ok(text) => Ok(text),
            Reply::Err(text) => Err(self.refusal(&text, login)),
            Reply::Continue(_) => {
                Err(self.violation("the server asked for more where it should have answered"))
            }
        }
    }

    /// Reads the lines that follow a `+OK` up to the lone `.`: the lines
    /// as sent, CRLFs included, dot-stuffing removed, the terminator
    /// dropped. `hint` is the expected size, `limit` the most accepted.
    pub(crate) fn body(&mut self, hint: usize, limit: usize) -> Result<Vec<u8>, RemoteError> {
        self.lines(None, hint, limit)
    }

    /// [`body`](Self::body) for a whole message, of the `size` the server
    /// announced for it.
    pub(crate) fn message(
        &mut self,
        size: Option<usize>,
        limit: usize,
    ) -> Result<Vec<u8>, RemoteError> {
        self.lines(size, size.unwrap_or(0), limit)
    }

    /// A server that ends its status line in CRLF should end these lines so
    /// too: a bare LF is part of a message then, and a dot after it means
    /// nothing. Taking it for the end would cut the message short, and let
    /// its sender write the answers to the commands that follow.
    ///
    /// Some servers send stored messages with bare LFs all the same, and
    /// `.` CRLF after them. That is the end once the message has its `size`.
    /// The size can count each bare LF as CRLF, but that is believed only
    /// where the first line, which the receiving server wrote, ends in a
    /// bare LF: elsewhere a sender could reach the size early with bare LFs.
    /// Without a size, that first line alone decides.
    fn lines(
        &mut self,
        size: Option<usize>,
        hint: usize,
        limit: usize,
    ) -> Result<Vec<u8>, RemoteError> {
        let mut out = Vec::with_capacity(hint.min(limit).min(RESERVE_MAX));
        // Whether the first line ended in a bare LF, and how many did.
        let mut bare_lines = false;
        let mut bare = 0_usize;
        loop {
            // A line that starts with a dot is either stuffed (the dot is
            // dropped) or the terminator (a dot and nothing else).
            let first = self.reader.fill_buf().map(|buffer| buffer.first().copied());
            let dot = first.map_err(|error| self.lost(&error))? == Some(b'.');
            let start = out.len();
            let at_line = !self.crlf || out.is_empty() || out.ends_with(b"\r\n");
            let dotted = dot && (at_line || bare_lines);
            if dotted {
                self.reader.consume(1);
            }
            // Room for the lines still allowed and for a terminator that
            // follows; a line that needs more is too long.
            let budget = u64::try_from(limit.saturating_sub(start))
                .unwrap_or(u64::MAX)
                .saturating_add(3);
            let read = Read::take(&mut self.reader, budget).read_until(b'\n', &mut out);
            if read.map_err(|error| self.lost(&error))? == 0 {
                return Err(self.closed());
            }
            if !out.ends_with(b"\n") {
                return Err(if out.len() > limit {
                    self.too_long(limit)
                } else {
                    self.closed()
                });
            }
            let line = out.get(start..).unwrap_or_default();
            let lone = if dotted {
                line == b"\r\n" || (line == b"\n" && !self.crlf)
            } else {
                dot && line == b".\r\n"
            };
            let complete = at_line
                || match size {
                    Some(size) => {
                        start >= size || (bare_lines && start.saturating_add(bare) >= size)
                    }
                    None => bare_lines,
                };
            if lone && complete {
                out.truncate(start);
                return Ok(out);
            }
            let ends_bare = !line.ends_with(b"\r\n");
            // A stuffed line has more than the one dot: this is content.
            let unstuffed = dotted && (line == b"\r\n" || line == b"\n");
            if start == 0 {
                bare_lines = ends_bare;
            }
            bare = bare.saturating_add(usize::from(ends_bare));
            if unstuffed {
                out.insert(start, b'.');
            }
            if out.len() > limit {
                return Err(self.too_long(limit));
            }
        }
    }

    fn too_long(&mut self, limit: usize) -> RemoteError {
        self.violation(format!("the server's answer is longer than {limit} octets"))
    }

    /// A failed read or write; after an interrupt, the interrupt is the cause.
    fn lost(&self, error: &io::Error) -> RemoteError {
        if self.link.interrupted() {
            no_connection("the session was interrupted")
        } else {
            from_io(error)
        }
    }

    /// The server hung up.
    fn closed(&self) -> RemoteError {
        if self.link.interrupted() {
            no_connection("the session was interrupted")
        } else {
            no_connection("the server closed the connection")
        }
    }
}

/// A status line: `+OK`, `-ERR` or `+`, the keyword in any case.
fn parse_reply(line: &[u8]) -> Option<Reply> {
    if let Some(rest) = after_word(line, b"+OK") {
        Some(Reply::Ok(text(rest)))
    } else if let Some(rest) = after_word(line, b"-ERR") {
        Some(Reply::Err(text(rest)))
    } else {
        after_word(line, b"+").map(|rest| Reply::Continue(text(rest)))
    }
}

/// What follows `word` at the start of `line`, when `word` is a whole word
/// there (so `+OKAY` is no `+OK`).
fn after_word<'a>(line: &'a [u8], word: &[u8]) -> Option<&'a [u8]> {
    let (head, rest) = line.split_at_checked(word.len())?;
    if !head.eq_ignore_ascii_case(word) {
        return None;
    }
    match rest.first() {
        None | Some(b' ' | b'\t') => Some(rest.trim_ascii()),
        Some(_) => None,
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines_parse_in_any_case() {
        assert_eq!(parse_reply(b"+OK"), Some(Reply::Ok(String::new())));
        assert_eq!(
            parse_reply(b"+ok 2 messages"),
            Some(Reply::Ok("2 messages".to_owned()))
        );
        assert_eq!(
            parse_reply(b"-ERR [AUTH] nope"),
            Some(Reply::Err("[AUTH] nope".to_owned()))
        );
        assert_eq!(parse_reply(b"+"), Some(Reply::Continue(String::new())));
        assert_eq!(
            parse_reply(b"+ dGVzdA=="),
            Some(Reply::Continue("dGVzdA==".to_owned()))
        );
    }

    #[test]
    fn lookalikes_are_not_status_lines() {
        assert_eq!(parse_reply(b"+OKAY"), None);
        assert_eq!(parse_reply(b"-ERRORS"), None);
        assert_eq!(parse_reply(b"+x"), None);
        assert_eq!(parse_reply(b"hello"), None);
        assert_eq!(parse_reply(b""), None);
    }
}
