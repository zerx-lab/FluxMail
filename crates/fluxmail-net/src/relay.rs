//! Carrying a connection through a TLS session with an HTTPS proxy.
//!
//! Everything else in this crate (the [`Transport`](crate::Transport), the
//! interrupt [`Link`](crate::Link), the HTTP clients) works on a plain
//! [`TcpStream`]; a TLS session with the proxy is not one. A pair of
//! loopback sockets stands in for it: the caller gets one end, and two
//! threads move bytes between the other end and the proxy's TLS session
//! until either side closes. The tunnel's own TLS to the mail server runs
//! inside, end to end, so the proxy only sees ciphertext.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use rustls::{ClientConnection, StreamOwned};

/// The most one read moves.
const CHUNK: usize = 16 * 1024;

/// The TLS session with the proxy and the socket its records leave by.
struct Session {
    conn: ClientConnection,
    wire: TcpStream,
}

impl Session {
    /// Sends what the session has queued: data, alerts, key updates.
    fn flush(&mut self) -> io::Result<()> {
        while self.conn.wants_write() {
            self.conn.write_tls(&mut self.wire)?;
        }
        Ok(())
    }

    /// Moves the plaintext the session holds into `out`. `true` once the
    /// proxy ended the stream, cleanly or not.
    fn drain(&mut self, out: &mut Vec<u8>) -> io::Result<bool> {
        let mut chunk = vec![0u8; CHUNK];
        loop {
            match self.conn.reader().read(&mut chunk) {
                Ok(0) => return Ok(true),
                Ok(count) => out.extend_from_slice(chunk.get(..count).unwrap_or_default()),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(true),
                Err(error) => return Err(error),
            }
        }
    }
}

fn lock(session: &Mutex<Session>) -> MutexGuard<'_, Session> {
    session.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Closes both sockets so that the other pump stops too.
struct Closer {
    client: TcpStream,
    wire: TcpStream,
}

impl Closer {
    fn close(&self) {
        drop(self.client.shutdown(Shutdown::Both));
        drop(self.wire.shutdown(Shutdown::Both));
    }
}

/// A socket whose bytes travel through `tunnel`, a TLS session with a
/// proxy that has already agreed to open the tunnel. `io` bounds each read
/// and write on the returned socket.
pub(crate) fn spawn(
    tunnel: StreamOwned<ClientConnection, TcpStream>,
    io: Duration,
) -> io::Result<TcpStream> {
    let StreamOwned { conn, sock } = tunnel;
    let (client, inner) = loopback_pair()?;
    client.set_read_timeout(Some(io))?;
    client.set_write_timeout(Some(io))?;
    client.set_nodelay(true)?;
    inner.set_nodelay(true)?;
    // The tunnel idles for as long as the mail connection does.
    sock.set_read_timeout(None)?;

    let closer = Closer {
        client: inner.try_clone()?,
        wire: sock.try_clone()?,
    };
    let wire_in = sock.try_clone()?;
    let mut session = Session { conn, wire: sock };
    // Bytes the server sent right behind the proxy's answer are already
    // decrypted; they come first.
    let mut early = Vec::new();
    let ended = session.drain(&mut early)?;
    let mut to_client = inner.try_clone()?;
    to_client.write_all(&early)?;
    if ended {
        closer.close();
        return Ok(client);
    }

    let shared = Arc::new(Mutex::new(session));
    let incoming = Arc::clone(&shared);
    let closing = Closer {
        client: closer.client.try_clone()?,
        wire: closer.wire.try_clone()?,
    };
    thread::Builder::new()
        .name("fluxmail-proxy-in".to_owned())
        .spawn(move || {
            if let Err(error) = pump_in(&incoming, wire_in, to_client) {
                log::debug!("the HTTPS proxy tunnel ended: {error}");
            }
            closing.close();
        })
        .inspect_err(|_| closer.close())?;
    thread::Builder::new()
        .name("fluxmail-proxy-out".to_owned())
        .spawn(move || {
            if let Err(error) = pump_out(&shared, inner) {
                log::debug!("the HTTPS proxy tunnel ended: {error}");
            }
            closer.close();
        })?;
    Ok(client)
}

/// Proxy to client: reads records off the wire, hands the plaintext on.
fn pump_in(session: &Mutex<Session>, mut wire: TcpStream, mut client: TcpStream) -> io::Result<()> {
    let mut buffer = vec![0u8; CHUNK];
    let mut plain = Vec::new();
    loop {
        let count = match wire.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let mut records = buffer.get(..count).unwrap_or_default();
        let ended = {
            let mut session = lock(session);
            let mut ended = false;
            while !records.is_empty() && !ended {
                if session.conn.read_tls(&mut records)? == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                session
                    .conn
                    .process_new_packets()
                    .map_err(io::Error::other)?;
                ended = session.drain(&mut plain)?;
            }
            session.flush()?;
            ended
        };
        client.write_all(&plain)?;
        plain.clear();
        if ended {
            return Ok(());
        }
    }
}

/// Client to proxy: reads plaintext off the loopback socket, sends records.
fn pump_out(session: &Mutex<Session>, mut client: TcpStream) -> io::Result<()> {
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let count = match client.read(&mut buffer) {
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let mut session = lock(session);
        if count == 0 {
            session.conn.send_close_notify();
            return session.flush();
        }
        session
            .conn
            .writer()
            .write_all(buffer.get(..count).unwrap_or_default())?;
        session.flush()?;
    }
}

/// Two connected loopback sockets: (the caller's, the relay's).
fn loopback_pair() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let client = TcpStream::connect(listener.local_addr()?)?;
    let expected = client.local_addr()?;
    // Another local process may connect to the listener first; only the
    // socket made just now is ours.
    for _ in 0..8 {
        let (server, from) = listener.accept()?;
        if from == expected {
            return Ok((client, server));
        }
    }
    Err(io::Error::other(
        "the relay's loopback socket was not the one connected",
    ))
}
