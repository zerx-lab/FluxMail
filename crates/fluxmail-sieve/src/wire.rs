//! The ManageSieve syntax (RFC 5804 section 4) over a connection: building
//! commands, and reading tokens, response lines and status lines.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::Arc;

use fluxmail_engine::{RemoteError, sasl};
use fluxmail_net::{TlsConfig, Transport};

use crate::error::{from_connect, from_io, no_connection, protocol};
use crate::transport::Link;

/// The longest atom or quoted string read. The RFC allows 1024 octets; the
/// margin tolerates servers that are lax about it.
const MAX_TOKEN: usize = 64 * 1024;
/// The longest literal read from a server. Scripts and their error messages
/// are kilobytes; the cap keeps a hostile `{4294967295}` from eating memory.
const MAX_LITERAL: usize = 16 * 1024 * 1024;
/// The most tokens on one line and the most lines in one response.
const MAX_ITEMS: usize = 16 * 1024;
/// What one response may cost: the bytes read for it, plus what holding each
/// of its tokens takes. The largest script fits, with room for the status
/// line or the listing around it; the limits above, multiplied, would not fit
/// in memory.
const MAX_RESPONSE: usize = MAX_LITERAL + 1024 * 1024;

/// One lexical unit of a response line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Token {
    /// An unquoted word: `OK`, `ACTIVE`, a response code name.
    Atom(String),
    /// A quoted string or a literal, unescaped. Bytes, because a literal is
    /// not guaranteed to be UTF-8.
    Text(Vec<u8>),
    /// `(`.
    Open,
    /// `)`.
    Close,
    /// The end of the line.
    Eol,
}

/// How a server ended a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Ok,
    No,
    Bye,
}

/// The status line that ends a response: `OK`, `NO` or `BYE`, an optional
/// response code and an optional human-readable message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Status {
    pub(crate) verdict: Verdict,
    /// The response code's name in upper case (`QUOTA/MAXSIZE`,
    /// `NONEXISTENT`); its arguments are dropped.
    pub(crate) code: Option<String>,
    /// The code's first string argument: the data of a `SASL` code (RFC 5804
    /// section 2.1, what a server adds to its success, as the exchange's last
    /// message), the URL of a `REFERRAL`.
    pub(crate) argument: Option<Vec<u8>>,
    pub(crate) text: String,
}

impl Status {
    /// The server's words for logs and errors: message and code.
    pub(crate) fn describe(&self) -> String {
        match (self.text.trim(), &self.code) {
            ("", None) => "no reason given".to_owned(),
            ("", Some(code)) => format!("[{code}]"),
            (text, None) => text.to_owned(),
            (text, Some(code)) => format!("{text} [{code}]"),
        }
    }

    /// The data of a `SASL` response code.
    pub(crate) fn sasl(&self) -> Option<&[u8]> {
        self.argument.as_deref().filter(|_| self.has_code("SASL"))
    }

    /// The URL of a `REFERRAL` response code (RFC 5804 section 1.3).
    pub(crate) fn referral(&self) -> Option<String> {
        let url = self
            .argument
            .as_deref()
            .filter(|_| self.has_code("REFERRAL"))?;
        Some(String::from_utf8_lossy(url).trim().to_owned())
    }

    /// Whether the code is `name` or one of its subcodes (`QUOTA` covers
    /// `QUOTA/MAXSIZE`).
    pub(crate) fn has_code(&self, name: &str) -> bool {
        self.code.as_deref().is_some_and(|code| {
            code == name
                || code
                    .strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }
}

/// One thing a server sent: a data line of a response, or the status line
/// that ends it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Line(Vec<Token>),
    Status(Status),
}

/// A whole response: its data lines, then its status.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Response {
    pub(crate) lines: Vec<Vec<Token>>,
    pub(crate) status: Status,
}

/// A command under construction. Strings go out quoted when they can be and
/// as literals when they cannot; script text always goes as a literal.
pub(crate) struct Command {
    bytes: Vec<u8>,
}

impl Command {
    pub(crate) fn new(verb: &str) -> Self {
        Self {
            bytes: verb.as_bytes().to_vec(),
        }
    }

    /// Appends `text` as a string argument.
    #[must_use]
    pub(crate) fn string(mut self, text: &str) -> Self {
        let quotable = text.len() <= 1024 && !text.contains(['\r', '\n', '\0']);
        if quotable {
            self.bytes.extend_from_slice(b" \"");
            for byte in text.bytes() {
                if matches!(byte, b'"' | b'\\') {
                    self.bytes.push(b'\\');
                }
                self.bytes.push(byte);
            }
            self.bytes.push(b'"');
            self
        } else {
            self.literal(text.as_bytes())
        }
    }

    /// Appends `bytes` as a non-synchronizing literal (`{n+}`), which the
    /// server takes without a continuation request.
    #[must_use]
    pub(crate) fn literal(mut self, bytes: &[u8]) -> Self {
        self.bytes.push(b' ');
        self.bytes
            .extend_from_slice(format!("{{{}+}}\r\n", bytes.len()).as_bytes());
        self.bytes.extend_from_slice(bytes);
        self
    }

    /// Appends a number argument.
    #[must_use]
    pub(crate) fn number(mut self, number: u32) -> Self {
        self.bytes
            .extend_from_slice(format!(" {number}").as_bytes());
        self
    }

    /// The command with its line break, ready to send.
    pub(crate) fn into_bytes(mut self) -> Vec<u8> {
        self.bytes.extend_from_slice(b"\r\n");
        self.bytes
    }
}

pub(crate) fn malformed(what: &str) -> RemoteError {
    protocol(format!("the server sent a malformed response: {what}"))
}

/// A buffered connection with the ManageSieve lexer on top.
pub(crate) struct Channel {
    reader: BufReader<Transport>,
    link: Arc<Link>,
    /// What is left of [`MAX_RESPONSE`] for the response being read.
    left: usize,
}

impl Channel {
    pub(crate) fn new(stream: Transport, link: Arc<Link>) -> Self {
        Self {
            reader: BufReader::new(stream),
            link,
            left: MAX_RESPONSE,
        }
    }

    /// Starts the count of a response that is read item by item;
    /// [`response`](Self::response) does so itself.
    pub(crate) fn begin_response(&mut self) {
        self.left = MAX_RESPONSE;
    }

    fn charge(&mut self, cost: usize) -> Result<(), RemoteError> {
        self.left = self
            .left
            .checked_sub(cost)
            .ok_or_else(|| protocol("the server sent a response larger than any script"))?;
        Ok(())
    }

    /// Takes the byte [`peek`](Self::peek) showed.
    fn bump(&mut self) -> Result<(), RemoteError> {
        self.charge(1)?;
        self.reader.consume(1);
        Ok(())
    }

    pub(crate) fn link(&self) -> &Arc<Link> {
        &self.link
    }

    /// Whether the connection is encrypted.
    pub(crate) fn encrypted(&self) -> bool {
        self.reader.get_ref().is_encrypted()
    }

    /// What a `-PLUS` mechanism binds to; `None` on a plain connection or
    /// before the handshake has run.
    pub(crate) fn channel_binding(&self) -> Option<sasl::ChannelBinding> {
        let binding = self.reader.get_ref().channel_binding()?;
        Some(sasl::ChannelBinding {
            kind: binding.kind,
            data: binding.data,
        })
    }

    /// Upgrades after STARTTLS. Bytes sent ahead of the handshake are
    /// refused because they arrived before encryption.
    pub(crate) fn start_tls(&mut self, config: &TlsConfig, host: &str) -> Result<(), RemoteError> {
        if !self.reader.buffer().is_empty() {
            return Err(protocol("the server sent data ahead of the TLS handshake"));
        }
        self.reader
            .get_mut()
            .start_tls(config, host)
            .map_err(from_connect)
    }

    /// Writes `bytes` (one or more whole commands) in one go.
    pub(crate) fn send(&mut self, bytes: &[u8]) -> Result<(), RemoteError> {
        let stream = self.reader.get_mut();
        stream
            .write_all(bytes)
            .and_then(|()| stream.flush())
            .map_err(|error| self.failure(&error))
    }

    /// What a failed read or write means: an interruption from another
    /// thread, or the network.
    fn failure(&self, error: &io::Error) -> RemoteError {
        if self.link.interrupted() {
            no_connection("the session was interrupted")
        } else {
            from_io(error)
        }
    }

    fn closed(&self) -> RemoteError {
        if self.link.interrupted() {
            no_connection("the session was interrupted")
        } else {
            no_connection("the server closed the connection")
        }
    }

    fn peek(&mut self) -> Result<Option<u8>, RemoteError> {
        loop {
            match self.reader.fill_buf() {
                Ok(buffer) => return Ok(buffer.first().copied()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(self.failure(&error)),
            }
        }
    }

    /// The next byte, which must exist.
    fn next_byte(&mut self) -> Result<u8, RemoteError> {
        let byte = self.peek()?.ok_or_else(|| self.closed())?;
        self.bump()?;
        Ok(byte)
    }

    /// Consumes a line break: CRLF, or a bare LF from a lax server.
    fn line_break(&mut self) -> Result<(), RemoteError> {
        match self.next_byte()? {
            b'\r' if self.peek()? == Some(b'\n') => self.bump(),
            b'\n' => Ok(()),
            _ => Err(malformed("a line break was expected")),
        }
    }

    /// The next token. Spaces between tokens are skipped; literals are read
    /// whole, so a token may be as long as the server's string.
    pub(crate) fn token(&mut self) -> Result<Token, RemoteError> {
        while matches!(self.peek()?, Some(b' ' | b'\t')) {
            self.bump()?;
        }
        self.charge(size_of::<Token>())?;
        match self.peek()?.ok_or_else(|| self.closed())? {
            b'\r' | b'\n' => self.line_break().map(|()| Token::Eol),
            b'"' => self.quoted().map(Token::Text),
            b'{' => self.literal().map(Token::Text),
            b'(' => self.bump().map(|()| Token::Open),
            b')' => self.bump().map(|()| Token::Close),
            _ => self.atom().map(Token::Atom),
        }
    }

    fn quoted(&mut self) -> Result<Vec<u8>, RemoteError> {
        self.bump()?;
        let mut text = Vec::new();
        loop {
            match self.next_byte()? {
                b'"' => return Ok(text),
                b'\\' => text.push(self.next_byte()?),
                b'\r' | b'\n' => return Err(malformed("a quoted string spans lines")),
                byte => text.push(byte),
            }
            if text.len() > MAX_TOKEN {
                return Err(malformed("a quoted string is too long"));
            }
        }
    }

    fn atom(&mut self) -> Result<String, RemoteError> {
        let mut word = Vec::new();
        while let Some(byte) = self.peek()? {
            if matches!(
                byte,
                b' ' | b'\t' | b'\r' | b'\n' | b'(' | b')' | b'"' | b'{'
            ) {
                break;
            }
            self.bump()?;
            word.push(byte);
            if word.len() > MAX_TOKEN {
                return Err(malformed("a word is too long"));
            }
        }
        Ok(String::from_utf8_lossy(&word).into_owned())
    }

    /// `{n}` or `{n+}`, a line break and `n` octets.
    fn literal(&mut self) -> Result<Vec<u8>, RemoteError> {
        self.bump()?;
        let mut length: u32 = 0;
        let mut digits = 0_usize;
        while let Some(digit @ b'0'..=b'9') = self.peek()? {
            self.bump()?;
            length = length
                .checked_mul(10)
                .and_then(|length| length.checked_add(u32::from(digit - b'0')))
                .ok_or_else(|| malformed("a literal is too long"))?;
            digits += 1;
        }
        if digits == 0 {
            return Err(malformed("a literal has no length"));
        }
        if self.peek()? == Some(b'+') {
            self.bump()?;
        }
        if self.next_byte()? != b'}' {
            return Err(malformed("a literal is not closed"));
        }
        self.line_break()?;
        let length = usize::try_from(length).map_err(|_| malformed("a literal is too long"))?;
        if length > MAX_LITERAL {
            return Err(protocol(format!(
                "the server sent a string of {length} bytes; at most {MAX_LITERAL} are accepted"
            )));
        }
        self.charge(length)?;
        let mut body = Vec::new();
        let read = (&mut self.reader)
            .take(u64::try_from(length).map_err(|_| malformed("a literal is too long"))?)
            .read_to_end(&mut body)
            .map_err(|error| self.failure(&error))?;
        if read != length {
            return Err(self.closed());
        }
        Ok(body)
    }

    /// The next data line or status line.
    pub(crate) fn item(&mut self) -> Result<Item, RemoteError> {
        let first = loop {
            match self.token()? {
                Token::Eol => {}
                token => break token,
            }
        };
        if let Token::Atom(word) = &first {
            let verdict = if word.eq_ignore_ascii_case("OK") {
                Some(Verdict::Ok)
            } else if word.eq_ignore_ascii_case("NO") {
                Some(Verdict::No)
            } else if word.eq_ignore_ascii_case("BYE") {
                Some(Verdict::Bye)
            } else {
                None
            };
            if let Some(verdict) = verdict {
                return self.status(verdict).map(Item::Status);
            }
        }
        let mut line = vec![first];
        loop {
            match self.token()? {
                Token::Eol => return Ok(Item::Line(line)),
                token => line.push(token),
            }
            if line.len() > MAX_ITEMS {
                return Err(malformed("a line has too many parts"));
            }
        }
    }

    /// The rest of a status line after its verdict: `[SP "(" code ")"]
    /// [SP string]`.
    fn status(&mut self, verdict: Verdict) -> Result<Status, RemoteError> {
        let mut code = None;
        let mut argument = None;
        let mut text = String::new();
        loop {
            match self.token()? {
                Token::Eol => break,
                Token::Open if code.is_none() => {
                    let (name, first) = self.code()?;
                    argument = first;
                    code = Some(name);
                }
                Token::Text(bytes) => text = String::from_utf8_lossy(&bytes).into_owned(),
                _ => {}
            }
        }
        Ok(Status {
            verdict,
            code,
            argument,
            text,
        })
    }

    /// A response code after its opening parenthesis: the name, in upper
    /// case, and its first string argument; the other arguments (nested
    /// lists included) are dropped up to the matching parenthesis.
    fn code(&mut self) -> Result<(String, Option<Vec<u8>>), RemoteError> {
        let name = match self.token()? {
            Token::Atom(name) => name.to_ascii_uppercase(),
            _ => return Err(malformed("a response code has no name")),
        };
        let mut argument = None;
        let mut depth = 1_usize;
        while depth > 0 {
            match self.token()? {
                Token::Open => depth += 1,
                Token::Close => depth -= 1,
                Token::Eol => return Err(malformed("a response code is not closed")),
                Token::Text(bytes) if depth == 1 && argument.is_none() => argument = Some(bytes),
                Token::Atom(_) | Token::Text(_) => {}
            }
        }
        Ok((name, argument))
    }

    /// Reads data lines up to and including the status line.
    pub(crate) fn response(&mut self) -> Result<Response, RemoteError> {
        self.begin_response();
        let mut lines = Vec::new();
        loop {
            match self.item()? {
                Item::Line(line) => lines.push(line),
                Item::Status(status) => return Ok(Response { lines, status }),
            }
            if lines.len() > MAX_ITEMS {
                return Err(malformed("a response has too many lines"));
            }
        }
    }
}
