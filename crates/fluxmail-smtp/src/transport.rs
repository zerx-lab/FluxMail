//! Raw connections: TCP with timeouts, the stream a session runs over and
//! the handle that ends a session from another thread.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use fluxmail_engine::{Interrupt, RemoteError};
use rustls::{ClientConnection, StreamOwned};

use crate::error::{from_io, no_connection};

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

impl Timeouts {
    /// How long the reply to the end of a message may take. Servers scan
    /// and queue a message before they answer (RFC 5321 section 4.5.3.2.6
    /// allows ten minutes), so this is longer than `io`.
    pub(crate) fn delivery(&self) -> Duration {
        self.io.saturating_mul(10)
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
                // Commands are small and the session batches them itself.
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

/// What a session reads and writes: the plain socket until STARTTLS has
/// run, a TLS stream from then on.
pub(crate) enum Transport {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Transport {
    /// The TCP socket underneath (below TLS, when there is any), for
    /// timeouts and for shutting the connection down.
    pub(crate) fn socket(&self) -> &TcpStream {
        match self {
            Self::Plain(tcp) => tcp,
            Self::Tls(stream) => stream.get_ref(),
        }
    }

    /// Ends TLS politely (`close_notify`) when there is any, then shuts
    /// the socket down. Failures are not worth reporting: the connection
    /// is being thrown away.
    pub(crate) fn close(&mut self) {
        if let Self::Tls(stream) = self {
            stream.conn.send_close_notify();
            drop(stream.flush());
        }
        drop(self.socket().shutdown(Shutdown::Both));
    }
}

impl Read for Transport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.read(buf),
            Self::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Transport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.write(buf),
            Self::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(tcp) => tcp.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

/// What a session shares with the threads that may end it. It outlives the
/// STARTTLS upgrade: the socket stays the same.
pub(crate) struct Link {
    /// A second handle on the connection's socket: shutting it down wakes
    /// a read blocked on the first.
    socket: TcpStream,
    interrupted: AtomicBool,
}

impl Link {
    pub(crate) fn new(socket: &TcpStream) -> Result<Self, RemoteError> {
        Ok(Self {
            socket: socket.try_clone().map_err(|e| from_io(&e))?,
            interrupted: AtomicBool::new(false),
        })
    }

    pub(crate) fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::Acquire)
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
