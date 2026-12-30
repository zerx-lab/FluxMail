//! The IMAP client protocol: tagged commands with literals in both
//! directions, and the answers collected up to the tagged completion.
//!
//! Reading is resumable: a read that times out in a wait (IDLE) leaves the
//! half-read answer where it was, so the next read goes on from there.

use std::io::{self, Read, Write};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{RemoteError, sasl};

use crate::command::{Command, Part};
use crate::error::{from_io, no_connection, protocol, refusal};
use crate::response::{self, Completion, Response, Status};
use crate::transport::Wire;

/// How much is read from the connection at once.
const READ_CHUNK: usize = 32 * 1024;

/// The longest line (a `SEARCH` answer listing every message of a big
/// mailbox is the long kind) and the largest literal a server may send.
const MAX_LINE: usize = 16 * 1024 * 1024;
const MAX_LITERAL: usize = 256 * 1024 * 1024;

/// How much of an announced literal is reserved ahead of its data.
const MAX_RESERVE: usize = 64 * 1024 * 1024;

/// A literal up to this size is sent in the same write as its command.
const SMALL_LITERAL: usize = 64 * 1024;

/// How much of an answer's start [`Client::note`] scans for a `BYE` or an
/// `[ALERT]`: past the tag, the status and the code.
const NOTED_HEAD: usize = 48;

const ALERT_CODE: &[u8] = b"[ALERT]";

/// The largest literal a server that offers LITERAL- (RFC 7888) takes
/// without a go-ahead.
const NON_SYNC_LITERAL_MINUS: usize = 4096;

/// What a command produced: the untagged answers that came before its
/// completion, as framed (literals inside), and the completion.
pub(crate) struct Answer {
    pub(crate) untagged: Vec<Vec<u8>>,
    pub(crate) completion: Completion,
}

impl Answer {
    /// The answer itself when the server said `OK`, else the refusal as an
    /// error.
    pub(crate) fn ok(self) -> Result<Self, RemoteError> {
        match refusal(&self.completion) {
            Some(error) => Err(error),
            None => Ok(self),
        }
    }
}

/// How a command that waits for the server's go-ahead after an `IDLE`
/// ended up.
pub(crate) enum IdleStart {
    /// The server entered IDLE; `untagged` came before its go-ahead.
    Waiting { tag: String, untagged: Vec<Vec<u8>> },
    /// The server did not take the command.
    Refused(Answer),
}

enum Fault {
    /// The deadline of a wait passed.
    Timeout,
    Failed(RemoteError),
}

/// A connection speaking IMAP.
pub(crate) struct Client {
    wire: Wire,
    /// Bytes read from the wire and not yet consumed: `input[start..]`.
    input: Vec<u8>,
    start: usize,
    /// The answer being read, literals included.
    current: Vec<u8>,
    /// Where the line being read starts in `current`.
    line_start: usize,
    /// Bytes of an announced literal still to read.
    literal_left: usize,
    tag: u32,
    literal_plus: bool,
    /// Whether literals up to [`NON_SYNC_LITERAL_MINUS`] bytes may be sent
    /// without waiting for the server's go-ahead (LITERAL-).
    literal_minus: bool,
    /// The texts of the `[ALERT]` responses (RFC 3501) read since the last
    /// [`take_alerts`](Self::take_alerts), tagged or not.
    alerts: Vec<String>,
    /// What the server said in the last `BYE` it sent: the reason for the
    /// connection that closes behind it.
    bye: Option<String>,
}

impl Client {
    pub(crate) fn new(wire: Wire) -> Self {
        Self {
            wire,
            input: Vec::new(),
            start: 0,
            current: Vec::new(),
            line_start: 0,
            literal_left: 0,
            tag: 0,
            literal_plus: false,
            literal_minus: false,
            alerts: Vec::new(),
            bye: None,
        }
    }

    /// Whether literals may be sent without waiting for the server's
    /// go-ahead: all of them with LITERAL+, those of at most 4096 bytes
    /// with LITERAL- (RFC 7888).
    pub(crate) fn set_literals(&mut self, plus: bool, minus: bool) {
        self.literal_plus = plus;
        self.literal_minus = minus;
    }

    /// Compresses the connection from now on. Call it right after the
    /// answer that started compression was read: bytes already buffered
    /// past it are compressed too.
    pub(crate) fn start_compression(&mut self) {
        let buffered = self.input.get(self.start..).unwrap_or_default().to_vec();
        self.input.clear();
        self.start = 0;
        self.wire.start_compression(&buffered);
    }

    /// Whether an answer, or part of one, was read from the connection
    /// already: reading it blocks no longer.
    pub(crate) fn has_buffered(&self) -> bool {
        self.start < self.input.len() || self.literal_left > 0 || !self.current.is_empty()
    }

    /// Starts a wait of at most `timeout` for [`read_until_deadline`]
    /// (Self::read_until_deadline).
    pub(crate) fn begin_wait(&mut self, timeout: Duration) -> Result<(), RemoteError> {
        self.wire.begin_wait(timeout)
    }

    pub(crate) fn end_wait(&mut self) -> Result<(), RemoteError> {
        self.wire.end_wait()
    }

    /// The next answer, as framed.
    pub(crate) fn read(&mut self) -> Result<Vec<u8>, RemoteError> {
        self.frame().map_err(|fault| match fault {
            Fault::Timeout => no_connection("timed out waiting for the server"),
            Fault::Failed(error) => error,
        })
    }

    /// The next answer, or `None` when the wait started with
    /// [`begin_wait`](Self::begin_wait) ran out first. An answer half read
    /// at the deadline is kept for the next call.
    pub(crate) fn read_until_deadline(&mut self) -> Result<Option<Vec<u8>>, RemoteError> {
        match self.frame() {
            Ok(response) => Ok(Some(response)),
            Err(Fault::Timeout) => Ok(None),
            Err(Fault::Failed(error)) => Err(error),
        }
    }

    /// Sends `command` and reads until its completion.
    pub(crate) fn command(&mut self, command: &Command) -> Result<Answer, RemoteError> {
        let tag = self.next_tag();
        let mut untagged = Vec::new();
        if let Some(completion) = self.send(&tag, command, &mut untagged)? {
            return Ok(Answer {
                untagged,
                completion,
            });
        }
        self.collect(&tag, untagged)
    }

    /// Sends all `commands` before reading any answer, and returns their
    /// answers in the order sent. Untagged answers go to the command whose
    /// completion followed them. Commands with literals are sent one after
    /// the other instead.
    pub(crate) fn pipeline(&mut self, commands: &[Command]) -> Result<Vec<Answer>, RemoteError> {
        if commands.iter().any(Command::has_literal) {
            return commands
                .iter()
                .map(|command| self.command(command))
                .collect();
        }
        let mut out = Vec::new();
        let mut tags = Vec::with_capacity(commands.len());
        for command in commands {
            let tag = self.next_tag();
            out.extend_from_slice(tag.as_bytes());
            out.push(b' ');
            for part in &command.parts {
                if let Part::Text(text) = part {
                    out.extend_from_slice(text.as_bytes());
                }
            }
            out.extend_from_slice(b"\r\n");
            tags.push(tag);
        }
        self.write_all(&out)?;
        self.flush()?;

        let mut answers: Vec<Option<Answer>> = commands.iter().map(|_| None).collect();
        let mut remaining = commands.len();
        let mut untagged = Vec::new();
        while remaining > 0 {
            let response = self.read()?;
            match response.first() {
                Some(b'*') => untagged.push(response),
                Some(b'+') => {}
                _ => {
                    let Some(Response::Tagged { tag, completion }) = response::parse(&response)
                    else {
                        return Err(self.unreadable());
                    };
                    let slot = tags
                        .iter()
                        .position(|sent| sent.as_bytes() == tag)
                        .and_then(|index| answers.get_mut(index))
                        .filter(|slot| slot.is_none());
                    if let Some(slot) = slot {
                        *slot = Some(Answer {
                            untagged: std::mem::take(&mut untagged),
                            completion,
                        });
                        remaining -= 1;
                    }
                }
            }
        }
        Ok(answers.into_iter().flatten().collect())
    }

    /// Whether the connection is encrypted, and what a `-PLUS` mechanism
    /// binds to (once the handshake has run).
    pub(crate) fn protection(&self) -> (bool, Option<sasl::ChannelBinding>) {
        (self.wire.encrypted(), self.wire.channel_binding())
    }

    /// `AUTHENTICATE mechanism` (RFC 3501 section 6.2.2) running the SASL
    /// exchange `sasl`: the client's first message goes with the command
    /// when the server takes initial responses (SASL-IR, RFC 4959) and the
    /// mechanism speaks first, else after the server's first go-ahead. Each
    /// further go-ahead carries a server challenge (SCRAM, CRAM-MD5, the
    /// final proof) or, for XOAUTH2 and OAUTHBEARER, the server's error
    /// report, which the exchange answers with an empty line before the
    /// server completes the command with `NO`.
    pub(crate) fn authenticate(
        &mut self,
        mechanism: &str,
        exchange: &mut sasl::Client,
        initial_response: bool,
    ) -> Result<Answer, RemoteError> {
        let tag = self.next_tag();
        if initial_response && exchange.starts_with_client() {
            let message = exchange.respond(&[])?;
            // An empty initial response is written `=` (RFC 4959).
            let encoded = if message.is_empty() {
                "=".to_owned()
            } else {
                STANDARD.encode(message)
            };
            self.write_all(format!("{tag} AUTHENTICATE {mechanism} {encoded}\r\n").as_bytes())?;
        } else {
            self.write_all(format!("{tag} AUTHENTICATE {mechanism}\r\n").as_bytes())?;
        }
        self.flush()?;
        let mut untagged = Vec::new();
        loop {
            let answer = self.read()?;
            match answer.first() {
                Some(b'+') => {
                    let challenge = challenge(&answer)?;
                    let reply = exchange.respond(&challenge)?;
                    self.write_all(format!("{}\r\n", STANDARD.encode(reply)).as_bytes())?;
                    self.flush()?;
                }
                Some(b'*') => untagged.push(answer),
                _ => {
                    let Some(Response::Tagged {
                        tag: got,
                        completion,
                    }) = response::parse(&answer)
                    else {
                        return Err(self.unreadable());
                    };
                    if got == tag.as_bytes() {
                        return Ok(Answer {
                            untagged,
                            completion,
                        });
                    }
                }
            }
        }
    }

    /// Sends `IDLE` and waits for the server's go-ahead.
    pub(crate) fn idle_start(&mut self) -> Result<IdleStart, RemoteError> {
        let tag = self.next_tag();
        self.write_all(format!("{tag} IDLE\r\n").as_bytes())?;
        self.flush()?;
        let mut untagged = Vec::new();
        loop {
            let answer = self.read()?;
            match answer.first() {
                Some(b'+') => return Ok(IdleStart::Waiting { tag, untagged }),
                Some(b'*') => untagged.push(answer),
                _ => {
                    let Some(Response::Tagged {
                        tag: got,
                        completion,
                    }) = response::parse(&answer)
                    else {
                        return Err(self.unreadable());
                    };
                    if got == tag.as_bytes() {
                        return Ok(IdleStart::Refused(Answer {
                            untagged,
                            completion,
                        }));
                    }
                }
            }
        }
    }

    /// Ends an IDLE: `DONE`, then everything up to the tagged completion.
    pub(crate) fn idle_stop(
        &mut self,
        tag: &str,
        untagged: Vec<Vec<u8>>,
    ) -> Result<Answer, RemoteError> {
        self.write_all(b"DONE\r\n")?;
        self.flush()?;
        self.collect(tag, untagged)
    }

    fn next_tag(&mut self) -> String {
        self.tag += 1;
        format!("A{}", self.tag)
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), RemoteError> {
        self.wire.write_all(bytes).map_err(|error| from_io(&error))
    }

    fn flush(&mut self) -> Result<(), RemoteError> {
        self.wire.flush().map_err(|error| from_io(&error))
    }

    /// Sends one command. `Some` when the server completed it before it
    /// was whole: it refused a literal.
    fn send(
        &mut self,
        tag: &str,
        command: &Command,
        untagged: &mut Vec<Vec<u8>>,
    ) -> Result<Option<Completion>, RemoteError> {
        let mut out = Vec::new();
        out.extend_from_slice(tag.as_bytes());
        out.push(b' ');
        for part in &command.parts {
            match part {
                Part::Text(text) => out.extend_from_slice(text.as_bytes()),
                Part::Literal { bytes, binary } => {
                    let tilde = if *binary { "~" } else { "" };
                    let non_sync = self.literal_plus
                        || (self.literal_minus && bytes.len() <= NON_SYNC_LITERAL_MINUS);
                    let plus = if non_sync { "+" } else { "" };
                    out.extend_from_slice(
                        format!("{tilde}{{{}{plus}}}\r\n", bytes.len()).as_bytes(),
                    );
                    if non_sync {
                        if bytes.len() <= SMALL_LITERAL {
                            out.extend_from_slice(bytes);
                        } else {
                            self.write_all(&out)?;
                            out.clear();
                            self.write_all(bytes)?;
                        }
                    } else {
                        self.write_all(&out)?;
                        out.clear();
                        self.flush()?;
                        if let Some(completion) = self.await_continuation(tag, untagged)? {
                            return Ok(Some(completion));
                        }
                        self.write_all(bytes)?;
                    }
                }
            }
        }
        out.extend_from_slice(b"\r\n");
        self.write_all(&out)?;
        self.flush()?;
        Ok(None)
    }

    /// Reads up to the server's go-ahead for a literal. `Some` when the
    /// command was completed instead.
    fn await_continuation(
        &mut self,
        tag: &str,
        untagged: &mut Vec<Vec<u8>>,
    ) -> Result<Option<Completion>, RemoteError> {
        loop {
            let answer = self.read()?;
            match answer.first() {
                Some(b'+') => return Ok(None),
                Some(b'*') => untagged.push(answer),
                _ => {
                    let Some(Response::Tagged {
                        tag: got,
                        completion,
                    }) = response::parse(&answer)
                    else {
                        return Err(self.unreadable());
                    };
                    if got == tag.as_bytes() {
                        return Ok(Some(completion));
                    }
                }
            }
        }
    }

    /// Reads answers up to the completion of command `tag`.
    fn collect(&mut self, tag: &str, mut untagged: Vec<Vec<u8>>) -> Result<Answer, RemoteError> {
        loop {
            let answer = self.read()?;
            match answer.first() {
                Some(b'*') => untagged.push(answer),
                // A go-ahead nobody asked for.
                Some(b'+') => {}
                _ => {
                    let Some(Response::Tagged {
                        tag: got,
                        completion,
                    }) = response::parse(&answer)
                    else {
                        return Err(self.unreadable());
                    };
                    if got == tag.as_bytes() {
                        return Ok(Answer {
                            untagged,
                            completion,
                        });
                    }
                }
            }
        }
    }

    /// Reads one whole answer: lines, and the literals they announce.
    fn frame(&mut self) -> Result<Vec<u8>, Fault> {
        loop {
            if self.literal_left > 0 {
                self.read_literal()?;
                self.line_start = self.current.len();
            }
            self.read_line()?;
            let announced = literal_length(self.current.get(self.line_start..).unwrap_or_default())
                .filter(|_| !ends_in_free_text(&self.current));
            match announced {
                Some(length) if length > MAX_LITERAL => {
                    return Err(Fault::Failed(
                        self.out_of_step("the server announced a literal that is too large"),
                    ));
                }
                Some(length) => {
                    self.literal_left = length;
                    self.current.reserve(length.min(MAX_RESERVE));
                }
                None => {
                    self.line_start = 0;
                    let frame = std::mem::take(&mut self.current);
                    self.note(&frame);
                    return Ok(frame);
                }
            }
        }
    }

    /// Appends the rest of the line being read, through its line feed.
    fn read_line(&mut self) -> Result<(), Fault> {
        loop {
            let available = self.input.get(self.start..).unwrap_or_default();
            if let Some(end) = available.iter().position(|byte| *byte == b'\n') {
                if let Some(line) = available.get(..=end) {
                    self.current.extend_from_slice(line);
                }
                self.start += end + 1;
                return Ok(());
            }
            self.current.extend_from_slice(available);
            self.start = self.input.len();
            if self.current.len() - self.line_start > MAX_LINE {
                return Err(Fault::Failed(
                    self.out_of_step("the server sent a line that is too long"),
                ));
            }
            self.fill()?;
        }
    }

    /// Appends the rest of the literal being read, straight from the wire
    /// once the buffer is used up.
    fn read_literal(&mut self) -> Result<(), Fault> {
        while self.literal_left > 0 {
            let available = self.input.get(self.start..).unwrap_or_default();
            if !available.is_empty() {
                let take = available.len().min(self.literal_left);
                if let Some(chunk) = available.get(..take) {
                    self.current.extend_from_slice(chunk);
                }
                self.start += take;
                self.literal_left -= take;
                continue;
            }
            let want = self.literal_left.min(READ_CHUNK * 8);
            let old = self.current.len();
            self.current.resize(old + want, 0);
            let outcome = match self.current.get_mut(old..) {
                Some(space) => self.wire.read(space),
                None => Ok(0),
            };
            match outcome {
                Ok(0) => {
                    self.current.truncate(old);
                    return Err(Fault::Failed(self.closed()));
                }
                Ok(read) => {
                    self.current.truncate(old + read);
                    self.literal_left -= read;
                }
                Err(error) => {
                    self.current.truncate(old);
                    return Err(self.fault(&error));
                }
            }
        }
        Ok(())
    }

    /// Reads more from the wire into the (empty) buffer.
    fn fill(&mut self) -> Result<(), Fault> {
        self.input.clear();
        self.start = 0;
        self.input.resize(READ_CHUNK, 0);
        let outcome = self.wire.read(&mut self.input);
        match outcome {
            Ok(0) => {
                self.input.clear();
                Err(Fault::Failed(self.closed()))
            }
            Ok(read) => {
                self.input.truncate(read);
                Ok(())
            }
            Err(error) => {
                self.input.clear();
                Err(self.fault(&error))
            }
        }
    }

    fn fault(&self, error: &io::Error) -> Fault {
        let timed_out = matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        );
        if timed_out && self.wire.waiting() {
            Fault::Timeout
        } else {
            Fault::Failed(from_io(error))
        }
    }

    /// The error of an answer that was not read to its end or makes no
    /// sense. What follows on the wire may be the rest of it, and a message
    /// could then pass for the completion of a later command, so the
    /// connection counts as lost.
    fn out_of_step(&self, message: &str) -> RemoteError {
        self.wire.abandon();
        no_connection(message)
    }

    fn unreadable(&self) -> RemoteError {
        self.out_of_step("the server sent an answer that cannot be read")
    }

    /// The error of a connection the server closed, with the reason of the
    /// `BYE` it sent first, when it sent one.
    fn closed(&self) -> RemoteError {
        match &self.bye {
            Some(reason) if !reason.is_empty() => {
                no_connection(format!("the server closed the connection: {reason}"))
            }
            _ => no_connection("the server closed the connection"),
        }
    }

    /// Keeps what a whole answer says that outlives the command it came
    /// with: an `[ALERT]`, and the reason of a `BYE`. Only the start of the
    /// answer is looked at, so a message that comes by costs a short scan.
    fn note(&mut self, frame: &[u8]) {
        let head = frame.get(..frame.len().min(NOTED_HEAD)).unwrap_or_default();
        let bye = head
            .get(..5)
            .is_some_and(|start| start.eq_ignore_ascii_case(b"* BYE"));
        let alert = head
            .windows(ALERT_CODE.len())
            .any(|window| window.eq_ignore_ascii_case(ALERT_CODE));
        if !bye && !alert {
            return;
        }
        let Some(Response::State(completion) | Response::Tagged { completion, .. }) =
            response::parse(frame)
        else {
            return;
        };
        if completion.status == Status::Bye {
            self.bye = Some(completion.text.clone());
        }
        let alerting = completion
            .code
            .as_ref()
            .is_some_and(|code| code.named("ALERT"));
        if alerting && !completion.text.is_empty() {
            self.alerts.push(completion.text);
        }
    }

    /// The texts of the `[ALERT]` responses that came in since the last
    /// call, in the order received.
    pub(crate) fn take_alerts(&mut self) -> Vec<String> {
        std::mem::take(&mut self.alerts)
    }
}

/// The base64 data of a continuation request (`+ data`), decoded; empty for
/// a bare `+`.
fn challenge(line: &[u8]) -> Result<Vec<u8>, RemoteError> {
    let data = line.get(1..).unwrap_or_default().trim_ascii();
    STANDARD
        .decode(data)
        .map_err(|_| protocol("the server's SASL challenge is not base64"))
}

/// Whether the end of `answer` is prose for a person, where `{n}` announces
/// nothing: a continuation request, or a status response (tagged, or an
/// untagged `OK`, `NO`, `BAD`, `BYE` or `PREAUTH`) outside its `[...]` code.
/// A server writes mailbox names and the like into that prose, so a sender
/// could otherwise have the client wait for bytes that never come.
fn ends_in_free_text(answer: &[u8]) -> bool {
    if answer.starts_with(b"+") {
        return true;
    }
    let mut words = answer.splitn(3, |byte| *byte == b' ');
    let (Some(tag), Some(status)) = (words.next(), words.next()) else {
        return false;
    };
    let statuses: [&[u8]; 5] = [b"OK", b"NO", b"BAD", b"BYE", b"PREAUTH"];
    if tag == b"*"
        && !statuses
            .iter()
            .any(|known| status.eq_ignore_ascii_case(known))
    {
        return false;
    }
    let rest = words.next().unwrap_or_default();
    !(rest.starts_with(b"[") && !rest.contains(&b']'))
}

/// The size of the literal a line announces by ending in `{n}`.
fn literal_length(line: &[u8]) -> Option<usize> {
    let line = line
        .strip_suffix(b"\r\n")
        .or_else(|| line.strip_suffix(b"\n"))?;
    let line = line.strip_suffix(b"}")?;
    let line = line.strip_suffix(b"+").unwrap_or(line);
    let digits = line
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let (before, number) = line.split_at(line.len().checked_sub(digits)?);
    if number.is_empty() || !before.ends_with(b"{") {
        return None;
    }
    std::str::from_utf8(number).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{ends_in_free_text, literal_length};

    #[test]
    fn only_a_code_still_open_holds_a_literal_in_a_status_response() {
        assert!(ends_in_free_text(b"* OK still here {200}\r\n"));
        assert!(ends_in_free_text(b"* bye gone {1}\r\n"));
        assert!(ends_in_free_text(b"A1 NO no such mailbox {9}\r\n"));
        assert!(ends_in_free_text(b"A1 OK [READ-WRITE] done {9}\r\n"));
        assert!(ends_in_free_text(b"+ send it {9}\r\n"));
        assert!(!ends_in_free_text(b"A1 NO [BADCHARSET ({5}\r\n"));
        assert!(!ends_in_free_text(b"* 1 FETCH (BODY[] {342}\r\n"));
        assert!(!ends_in_free_text(b"* LIST () \"/\" {3}\r\n"));
    }

    #[test]
    fn a_line_ending_in_a_size_announces_a_literal() {
        assert_eq!(literal_length(b"* 1 FETCH (BODY[] {342}\r\n"), Some(342));
        assert_eq!(literal_length(b"* 1 FETCH (BINARY[1] ~{3}\r\n"), Some(3));
        assert_eq!(literal_length(b"A1 OK done\r\n"), None);
        assert_eq!(literal_length(b"* LIST () \"/\" \"a{1}\"\r\n"), None);
        assert_eq!(literal_length(b"* LIST () \"/\" {}\r\n"), None);
    }
}
