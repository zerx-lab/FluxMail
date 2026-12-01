//! Raw connections: TCP with timeouts, the stream the IMAP client runs over,
//! and the handle that ends a session from another thread.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use fluxmail_engine::{Interrupt, RemoteError};
use rustls::{ClientConnection, StreamOwned};

use crate::deflate::Deflate;
use crate::error::{from_io, no_connection};

/// What a [`Wire`] reads and writes: a TLS stream in production, a plain
/// socket in tests that script a server.
pub(crate) trait Stream: Read + Write + Send {
    /// The TCP socket underneath (below TLS, when there is any), for
    /// timeouts and for shutting the connection down.
    fn socket(&self) -> &TcpStream;
}

impl Stream for TcpStream {
    fn socket(&self) -> &TcpStream {
        self
    }
}

impl Stream for StreamOwned<ClientConnection, TcpStream> {
    fn socket(&self) -> &TcpStream {
        self.get_ref()
    }
}

/// How long a connection waits on the network.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timeouts {
    /// For each address a host resolves to.
    pub(crate) connect: Duration,
    /// For each single read or write; a long transfer is not cut short as
    /// long as bytes keep moving.
    pub(crate) io: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(15),
            io: Duration::from_secs(30),
        }
    }
}

/// Connects to the first address of `host` that answers, with read and
/// write timeouts set. Name resolution itself is not bounded by `timeouts`.
pub(crate) fn connect(host: &str, port: u16, timeouts: Timeouts) -> Result<TcpStream, RemoteError> {
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|error| no_connection(format!("cannot resolve {host}: {error}")))?;
    let mut last_error = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, timeouts.connect) {
            Ok(tcp) => {
                tcp.set_read_timeout(Some(timeouts.io))
                    .map_err(|e| from_io(&e))?;
                tcp.set_write_timeout(Some(timeouts.io))
                    .map_err(|e| from_io(&e))?;
                // Commands are small and each waits for its answer.
                tcp.set_nodelay(true).map_err(|e| from_io(&e))?;
                return Ok(tcp);
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(match last_error {
        Some(error) => no_connection(format!("cannot connect to {host}:{port}: {error}")),
        None => no_connection(format!("{host} has no address")),
    })
}

/// What a session shares with its [`Wire`] and with the threads that may
/// end it.
pub(crate) struct Link {
    /// A second handle on the connection's socket: shutting it down wakes
    /// a read blocked on the first.
    socket: TcpStream,
    interrupted: AtomicBool,
    /// Set when a read or write failed for good.
    failed: AtomicBool,
}

impl Link {
    fn new(socket: &TcpStream) -> Result<Self, RemoteError> {
        Ok(Self {
            socket: socket.try_clone().map_err(|e| from_io(&e))?,
            interrupted: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        })
    }

    pub(crate) fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::Acquire)
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub(crate) fn fail(&self) {
        self.failed.store(true, Ordering::Release);
    }
}

impl Interrupt for Link {
    fn interrupt(&self) {
        // The flag goes first: whoever wakes up from the shutdown sees it.
        self.interrupted.store(true, Ordering::Release);
        // A socket that is already closed has nothing left to shut down.
        drop(self.socket.shutdown(Shutdown::Both));
    }
}

/// The stream the IMAP client reads and writes. It adds what the stream
/// does not offer: COMPRESS=DEFLATE, an overall deadline for a wait (IDLE)
/// that keepalive lines from the server do not push back, and a record of
/// failures.
pub(crate) struct Wire {
    stream: Box<dyn Stream>,
    /// Set once the connection is compressed.
    deflate: Option<Deflate>,
    link: Arc<Link>,
    /// The read timeout of ordinary commands, put back after a wait.
    io_timeout: Option<Duration>,
    /// When the wait in progress ends; `None` outside one.
    deadline: Option<Instant>,
}

impl Wire {
    pub(crate) fn new(stream: Box<dyn Stream>) -> Result<(Self, Arc<Link>), RemoteError> {
        let link = Arc::new(Link::new(stream.socket())?);
        let io_timeout = stream.socket().read_timeout().map_err(|e| from_io(&e))?;
        let wire = Self {
            stream,
            deflate: None,
            link: Arc::clone(&link),
            io_timeout,
            deadline: None,
        };
        Ok((wire, link))
    }

    /// Compresses everything read and written from now on. `received` holds
    /// the bytes already read past the answer that started compression.
    pub(crate) fn start_compression(&mut self, received: &[u8]) {
        self.deflate = Some(Deflate::new(received));
    }

    /// Starts a wait of at most `timeout`: reads fail with
    /// [`io::ErrorKind::TimedOut`] once it has passed, however many lines
    /// the server sends in between.
    pub(crate) fn begin_wait(&mut self, timeout: Duration) -> Result<(), RemoteError> {
        let deadline = now()
            .checked_add(timeout)
            .ok_or_else(|| no_connection("the wait is too long"))?;
        self.deadline = Some(deadline);
        Ok(())
    }

    /// Ends a wait and puts the ordinary read timeout back.
    pub(crate) fn end_wait(&mut self) -> Result<(), RemoteError> {
        self.deadline = None;
        self.stream
            .socket()
            .set_read_timeout(self.io_timeout)
            .map_err(|e| from_io(&e))
    }

    /// Whether a wait is in progress.
    pub(crate) fn waiting(&self) -> bool {
        self.deadline.is_some()
    }

    /// Records `error` as a failure of the connection, unless it is only
    /// the wait running out or a retry (`EINTR`) the caller handles.
    fn note(&self, error: &io::Error, timeout_expected: bool) {
        let benign = match error.kind() {
            io::ErrorKind::Interrupted => true,
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => timeout_expected,
            _ => false,
        };
        if !benign {
            self.link.fail();
        }
    }
}

impl Read for Wire {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            // The socket's timeout counts from each read, so it is set to
            // what is left of the wait before every one.
            let Some(left) = deadline
                .checked_duration_since(now())
                .filter(|left| !left.is_zero())
            else {
                return Err(io::ErrorKind::TimedOut.into());
            };
            self.stream.socket().set_read_timeout(Some(left))?;
        }
        let outcome = match &mut self.deflate {
            Some(deflate) => deflate.read(&mut self.stream, buf),
            None => self.stream.read(buf),
        };
        match outcome {
            Ok(0) if !buf.is_empty() => {
                self.link.fail();
                Ok(0)
            }
            Err(error) => {
                self.note(&error, self.deadline.is_some());
                Err(error)
            }
            outcome => outcome,
        }
    }
}

impl Write for Wire {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let outcome = match &mut self.deflate {
            Some(deflate) => deflate.write(&mut self.stream, buf),
            None => self.stream.write(buf),
        };
        outcome.inspect_err(|e| self.note(e, false))
    }

    fn flush(&mut self) -> io::Result<()> {
        let outcome = match &mut self.deflate {
            Some(deflate) => deflate.flush(&mut self.stream),
            None => self.stream.flush(),
        };
        outcome.inspect_err(|e| self.note(e, false))
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "a wait on a socket is bounded by the real clock"
)]
fn now() -> Instant {
    Instant::now()
}
