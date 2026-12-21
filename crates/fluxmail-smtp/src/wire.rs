//! The connection a session talks over: replies read line by line, commands
//! written in batches.

use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{RemoteError, sasl};
use fluxmail_net::{Timeouts, TlsConfig, Transport};

use crate::error::{from_connect, from_io, no_connection, protocol};
use crate::reply::{Reply, split_line};
use crate::transport::Link;

/// The longest reply line accepted (RFC 5321 allows 512 octets), how many
/// lines and bytes one reply may have: whoever sits on the wire is not
/// trusted, so none of these may grow without limit.
const MAX_LINE: u64 = 8 * 1024;
const MAX_LINES: usize = 128;
const MAX_REPLY: usize = 64 * 1024;

/// What a batch of writes collects before it reaches the socket. A write
/// larger than this goes straight through; small ones (commands, the lines
/// of a message) share a TLS record.
const WRITE_BUFFER: usize = 16 * 1024;

pub(crate) struct Wire {
    reader: BufReader<Transport>,
    link: Arc<Link>,
    timeouts: Timeouts,
    /// Set once the conversation cannot go on in step: a read or write
    /// failed, a reply made no sense, or the server said goodbye (421).
    /// Nothing more is sent after that.
    poisoned: bool,
}

impl Wire {
    pub(crate) fn new(transport: Transport, timeouts: Timeouts) -> Result<Self, RemoteError> {
        let link = Arc::new(Link::new(transport.socket())?);
        Ok(Self {
            reader: BufReader::new(transport),
            link,
            timeouts,
            poisoned: false,
        })
    }

    pub(crate) fn link(&self) -> Arc<Link> {
        Arc::clone(&self.link)
    }

    pub(crate) fn timeouts(&self) -> Timeouts {
        self.timeouts
    }

    pub(crate) fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Declares the conversation out of step; see the field.
    pub(crate) fn poison(&mut self) {
        self.poisoned = true;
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

    /// Upgrades the connection to TLS, after the server has agreed to
    /// STARTTLS. The handshake runs on the next read or write.
    pub(crate) fn start_tls(&mut self, config: &TlsConfig, host: &str) -> Result<(), RemoteError> {
        // Bytes that arrived with the answer were sent before encryption
        // began; they must not be mistaken for part of the TLS stream.
        if !self.reader.buffer().is_empty() {
            return Err(protocol("the server sent data ahead of the TLS handshake"));
        }
        self.reader
            .get_mut()
            .start_tls(config, host)
            .map_err(from_connect)
    }

    /// Sets how long one read waits.
    pub(crate) fn set_read_timeout(&mut self, timeout: Duration) -> Result<(), RemoteError> {
        let outcome = self
            .reader
            .get_ref()
            .socket()
            .set_read_timeout(Some(timeout));
        outcome.map_err(|error| self.failed(&error))
    }

    /// Writes `command` and reads the reply to it.
    pub(crate) fn exchange(&mut self, command: &[u8]) -> Result<Reply, RemoteError> {
        self.send(command)?;
        self.read_reply()
    }

    /// Writes `bytes` and flushes them.
    pub(crate) fn send(&mut self, bytes: &[u8]) -> Result<(), RemoteError> {
        if self.poisoned {
            return Err(self.lost(no_connection("the connection is closed")));
        }
        let out = self.reader.get_mut();
        out.write_all(bytes)
            .and_then(|()| out.flush())
            .map_err(|error| self.failed(&error))
    }

    /// Lets `fill` write to the connection through a buffer, then flushes
    /// it: everything `fill` writes leaves in as few packets as possible.
    pub(crate) fn write_with(
        &mut self,
        fill: impl FnOnce(&mut BufWriter<&mut Transport>) -> io::Result<()>,
    ) -> Result<(), RemoteError> {
        if self.poisoned {
            return Err(self.lost(no_connection("the connection is closed")));
        }
        let mut out = BufWriter::with_capacity(WRITE_BUFFER, self.reader.get_mut());
        let outcome = fill(&mut out).and_then(|()| out.flush());
        // Never let BufWriter retry pending bytes on drop after a failed write.
        drop(out.into_parts());
        outcome.map_err(|error| self.failed(&error))
    }

    /// Reads one reply, however many lines it has.
    pub(crate) fn read_reply(&mut self) -> Result<Reply, RemoteError> {
        self.read_reply_framed(false)
    }

    /// Reads the final handoff reply. Each line needs its complete CRLF
    /// terminator before its code can resolve acceptance.
    pub(crate) fn read_final_reply(&mut self) -> Result<Reply, RemoteError> {
        self.read_reply_framed(true)
    }

    fn read_reply_framed(&mut self, require_crlf: bool) -> Result<Reply, RemoteError> {
        let (code, mut last, text) = self.read_reply_line(require_crlf)?;
        let mut size = text.len();
        let mut lines = vec![text];
        while !last {
            if lines.len() >= MAX_LINES || size >= MAX_REPLY {
                return Err(self.malformed("the server sent an over-long reply"));
            }
            let (line_code, line_last, text) = self.read_reply_line(require_crlf)?;
            if line_code != code {
                return Err(self.malformed("the server mixed reply codes in one reply"));
            }
            size = size.saturating_add(text.len());
            lines.push(text);
            last = line_last;
        }
        if code == 421 {
            // The server is closing the connection (RFC 5321 section 3.8).
            self.poisoned = true;
        }
        Ok(Reply { code, lines })
    }

    /// Ends the connection: TLS `close_notify`, then the socket.
    pub(crate) fn close(&mut self) {
        self.reader.get_mut().close();
    }

    fn read_reply_line(&mut self, require_crlf: bool) -> Result<(u16, bool, String), RemoteError> {
        let mut line = self.read_line(require_crlf)?;
        let Some((code, last, skip)) = split_line(&line) else {
            return Err(self.malformed("the server sent a reply line that is not SMTP"));
        };
        // `skip` ends after the ASCII code and separator: a char boundary.
        line.replace_range(..skip, "");
        Ok((code, last, line))
    }

    fn read_line(&mut self, require_crlf: bool) -> Result<String, RemoteError> {
        let mut line = Vec::new();
        let read = Read::take(&mut self.reader, MAX_LINE).read_until(b'\n', &mut line);
        match read {
            Ok(0) => Err(self.lost(no_connection("the server closed the connection"))),
            Ok(_) if line.ends_with(b"\n") => {
                if require_crlf && !line.ends_with(b"\r\n") {
                    return Err(self.malformed("the final reply line did not end with CRLF"));
                }
                let text = String::from_utf8_lossy(&line);
                Ok(text.trim_end_matches(['\r', '\n']).to_owned())
            }
            Ok(_) => Err(self.malformed("the server sent an incomplete or over-long reply line")),
            Err(error) => Err(self.failed(&error)),
        }
    }

    /// A failed read or write ends the conversation.
    fn failed(&mut self, error: &io::Error) -> RemoteError {
        self.lost(from_io(error))
    }

    /// The conversation is over: `error` says why, unless another thread
    /// ended it on purpose.
    fn lost(&mut self, error: RemoteError) -> RemoteError {
        self.poisoned = true;
        if self.link.interrupted() {
            no_connection("the session was interrupted")
        } else {
            error
        }
    }

    /// A reply that breaks the protocol: the conversation cannot be trusted
    /// to be in step any more.
    fn malformed(&mut self, message: &str) -> RemoteError {
        self.lost(protocol(message))
    }
}
