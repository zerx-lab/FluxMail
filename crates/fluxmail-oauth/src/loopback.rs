//! The local listener that catches the browser's redirect (RFC 8252
//! section 7.3).
//!
//! It starts listening when the sign-in begins, on a thread of its own, so
//! a quick browser is never turned away, and hands the first answer over a
//! channel. That also gives `wait` its timeout without reading a clock
//! here, and `interrupt` a way to wake a blocked `wait`.
//!
//! A provider that redirects to an address the host app claims (a
//! private-use scheme, RFC 8252 section 7.1, or a claimed `https` address)
//! has no listener to start: [`Loopback::detached`] keeps the wait and the
//! interrupt, and the redirect arrives through `complete`.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use fluxmail_engine::{AuthError, AuthErrorKind, Interrupt};

use crate::redirect::{self, NoCode};

/// The most a request's head may take before the listener gives up on it.
const MAX_HEAD: usize = 8 * 1024;

/// How long the listener waits for a browser connection to say something. A
/// browser sends its request as soon as it connects, but also opens
/// speculative connections that stay silent; the listener serves one
/// connection at a time, so this bounds how long such a connection holds the
/// real redirect up.
const IO_TIMEOUT: Duration = Duration::from_secs(1);

/// How long waking the listener may take to connect.
const WAKE_TIMEOUT: Duration = Duration::from_secs(1);

/// How long closing waits for the listener to let go of its port: longer than
/// a silent connection can hold it up ([`IO_TIMEOUT`]).
const RELEASE_TIMEOUT: Duration = Duration::from_secs(2);

/// What reaches the sign-in from the listener thread or an interrupt.
enum Event {
    /// The answer: an authorization code, or why there is none.
    Answer(Result<String, AuthError>),
    /// [`Interrupt::interrupt`] was called.
    Cancelled,
}

/// How a [`Loopback::wait`] ended.
pub(crate) enum Arrival {
    /// The browser came back.
    Answer(Result<String, AuthError>),
    /// The sign-in was interrupted, now or earlier.
    Cancelled,
    /// Nothing happened within the timeout.
    TimedOut,
}

/// State the listener thread, the sign-in and its interrupter share.
struct Shared {
    /// The listener thread must end.
    closed: AtomicBool,
    /// The sign-in was interrupted; sticky.
    cancelled: AtomicBool,
    /// Where the listener listens; `None` when there is no listener.
    addr: Option<SocketAddr>,
    /// The listener's port is free again.
    released: Mutex<bool>,
    release: Condvar,
    events: Sender<Event>,
}

impl Shared {
    /// Ends the listener thread and waits until its port is free, as the next
    /// sign-in may need the same one. The thread blocks in `accept`, so a
    /// connection to its own port wakes it.
    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let Some(addr) = self.addr else {
            return;
        };
        // Once released, the port may be another sign-in's.
        if *self.released.lock().unwrap_or_else(PoisonError::into_inner) {
            return;
        }
        drop(TcpStream::connect_timeout(&addr, WAKE_TIMEOUT));
        let released = self.released.lock().unwrap_or_else(PoisonError::into_inner);
        drop(
            self.release
                .wait_timeout_while(released, RELEASE_TIMEOUT, |released| !*released),
        );
    }

    /// The listener is gone.
    fn mark_released(&self) {
        *self.released.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.release.notify_all();
    }
}

impl Interrupt for Shared {
    fn interrupt(&self) {
        self.cancelled.store(true, Ordering::Release);
        // The receiver is gone only when the sign-in itself is.
        drop(self.events.send(Event::Cancelled));
        self.close();
    }
}

/// Binds a listening socket. [`bind`] is the real one; a test passes its own
/// to simulate a host without an IPv4 loopback interface.
pub(crate) type Bind = fn(SocketAddr) -> io::Result<TcpListener>;

pub(crate) fn bind(addr: SocketAddr) -> io::Result<TcpListener> {
    TcpListener::bind(addr)
}

/// A listening loopback port, or none, and the answer it is waiting for.
pub(crate) struct Loopback {
    shared: Arc<Shared>,
    events: Receiver<Event>,
}

impl Loopback {
    /// Listens on the loopback interface for the redirect carrying `state`:
    /// on `port`, or on a free one when `None`. It listens on `127.0.0.1`,
    /// or on `[::1]` when `bind` cannot (a host may lack either, and a client
    /// should not assume which: RFC 8252 section 7.3). The address it
    /// listens on comes with it: its port is the one the redirect names.
    pub(crate) fn start(
        state: String,
        port: Option<NonZeroU16>,
        bind: Bind,
    ) -> Result<(Self, SocketAddr), AuthError> {
        let listener = bind_loopback(port.map_or(0, NonZeroU16::get), bind)?;
        let addr = listener
            .local_addr()
            .map_err(|error| local(format!("cannot read the loopback address: {error}")))?;
        let loopback = Self::new(Some(addr));
        let server = Arc::clone(&loopback.shared);
        // Detached: the thread ends with the first answer or `close`.
        thread::Builder::new()
            .name("fluxmail-oauth-loopback".to_owned())
            .spawn(move || {
                serve(&listener, &state, &server);
                drop(listener);
                server.mark_released();
            })
            .map_err(|error| {
                loopback.shared.mark_released();
                local(format!("cannot start the loopback listener: {error}"))
            })?;
        Ok((loopback, addr))
    }

    /// No listener: the host catches the redirect and passes it on. Nothing
    /// ever arrives, so `wait` ends only by its timeout or an interrupt.
    pub(crate) fn detached() -> Self {
        Self::new(None)
    }

    fn new(addr: Option<SocketAddr>) -> Self {
        let (events, receiver) = mpsc::channel();
        Self {
            shared: Arc::new(Shared {
                closed: AtomicBool::new(false),
                cancelled: AtomicBool::new(false),
                addr,
                released: Mutex::new(false),
                release: Condvar::new(),
                events,
            }),
            events: receiver,
        }
    }

    /// Whether [`Interrupt::interrupt`] was called.
    pub(crate) fn cancelled(&self) -> bool {
        self.shared.cancelled.load(Ordering::Acquire)
    }

    /// Stops listening; the sign-in finished some other way.
    pub(crate) fn close(&self) {
        self.shared.close();
    }

    /// A handle that cancels the sign-in from another thread.
    pub(crate) fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::<Shared>::clone(&self.shared)
    }

    /// Blocks until the browser's answer arrives, the sign-in is interrupted
    /// or `timeout` passes.
    pub(crate) fn wait(&self, timeout: Duration) -> Arrival {
        let event = self.events.recv_timeout(timeout);
        if self.cancelled() {
            return Arrival::Cancelled;
        }
        match event {
            Ok(Event::Answer(answer)) => Arrival::Answer(answer),
            Ok(Event::Cancelled) => Arrival::Cancelled,
            Err(RecvTimeoutError::Timeout) => Arrival::TimedOut,
            Err(RecvTimeoutError::Disconnected) => {
                Arrival::Answer(Err(local("the loopback listener stopped".to_owned())))
            }
        }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.shared.close();
    }
}

/// Binds `127.0.0.1:port`, or `[::1]:port` when that fails. A port somebody
/// else holds is no reason to try the other interface: the provider sends
/// the browser to the address it was given, whoever listens there.
fn bind_loopback(port: u16, bind: Bind) -> Result<TcpListener, AuthError> {
    let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let v4_error = match bind(v4) {
        Ok(listener) => return Ok(listener),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            return Err(local(format!("cannot listen on {v4}: {error}")));
        }
        Err(error) => error,
    };
    bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))).map_err(|v6_error| {
        local(format!(
            "cannot listen on the loopback address: {v4_error} (IPv4), {v6_error} (IPv6)"
        ))
    })
}

fn local(message: String) -> AuthError {
    AuthError::new(AuthErrorKind::Unreachable, message)
}

/// The listener thread: answers connections until one carries the redirect.
fn serve(listener: &TcpListener, state: &str, shared: &Shared) {
    loop {
        let accepted = listener.accept();
        if shared.closed.load(Ordering::Acquire) {
            return;
        }
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(error) => {
                drop(shared.events.send(Event::Answer(Err(local(format!(
                    "the loopback listener failed: {error}"
                ))))));
                return;
            }
        };
        if let Some(answer) = handle(stream, state, shared) {
            drop(shared.events.send(Event::Answer(answer)));
            return;
        }
    }
}

/// Reads one request. `Some` when it was the redirect, with what it
/// carried; `None` for anything else (a favicon fetch, a stray request, a
/// silent speculative connection, the redirect of an earlier sign-in whose
/// page was still open), which is answered and left behind.
fn handle(
    mut stream: TcpStream,
    state: &str,
    shared: &Shared,
) -> Option<Result<String, AuthError>> {
    stream.set_read_timeout(Some(IO_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(IO_TIMEOUT)).ok()?;
    let head = read_head(&mut stream, shared)?;
    let request_line = head.lines().next()?;
    let mut words = request_line.split(' ');
    let method = words.next()?;
    let target = words.next()?;
    if method != "GET" {
        respond(
            &mut stream,
            "405 Method Not Allowed",
            "Allow: GET\r\n",
            &message("Not a sign-in redirect."),
        );
        return None;
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/" {
        respond(
            &mut stream,
            "404 Not Found",
            "",
            &message("Not a sign-in redirect."),
        );
        return None;
    }
    if !redirect::is_answer(query) {
        log::debug!("loopback: a request without a sign-in answer");
        respond(
            &mut stream,
            "400 Bad Request",
            "",
            &message("Not a sign-in redirect."),
        );
        return None;
    }
    match redirect::authorization_code(query, state) {
        Ok(code) => {
            respond(
                &mut stream,
                "200 OK",
                "",
                &message("You can close this window."),
            );
            Some(Ok(code))
        }
        Err(NoCode::Refused(error)) => {
            respond(
                &mut stream,
                "400 Bad Request",
                "",
                &message(
                    "Sign-in did not complete. You can close this window and try again in FluxMail.",
                ),
            );
            Some(Err(error))
        }
        Err(NoCode::Unrelated(error)) => {
            log::debug!("loopback: {error}");
            respond(
                &mut stream,
                "400 Bad Request",
                "",
                &message("This page does not belong to the current sign-in."),
            );
            None
        }
    }
}

/// The request line and headers, up to the blank line that ends them. `None`
/// as well once the listener must end: a client that sends a byte at a time
/// would hold it up otherwise.
fn read_head(stream: &mut TcpStream, shared: &Shared) -> Option<String> {
    let mut head = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 || shared.closed.load(Ordering::Acquire) {
            return None;
        }
        head.extend_from_slice(chunk.get(..read)?);
        if head.windows(4).any(|window| window == b"\r\n\r\n")
            || head.windows(2).any(|window| window == b"\n\n")
        {
            return Some(String::from_utf8_lossy(&head).into_owned());
        }
        if head.len() > MAX_HEAD {
            return None;
        }
    }
}

/// A self-contained page (no external resources, so the redirect's code
/// cannot leak through a referrer or a request). `text` is always a fixed
/// string, never anything from the request.
fn message(text: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"light dark\"><title>FluxMail</title>\
         <style>body{{font:16px system-ui,sans-serif;margin:0;min-height:100vh;\
         display:grid;place-items:center;text-align:center}}</style></head>\
         <body><main><h1>FluxMail</h1><p>{text}</p></main></body></html>"
    )
}

fn respond(stream: &mut TcpStream, status: &str, extra_headers: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
         {extra_headers}Connection: close\r\n\r\n{body}",
        body.len()
    );
    // The browser may be gone already; the answer was read either way.
    if stream.write_all(response.as_bytes()).is_ok() {
        drop(stream.flush());
    }
    drop(stream.shutdown(Shutdown::Write));
}
