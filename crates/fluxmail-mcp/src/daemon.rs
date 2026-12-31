//! The background process that holds the engine for every session; see
//! [`ipc`](crate::ipc).

use std::{
    fs::File,
    io::{self, BufReader, Read},
    mem::ManuallyDrop,
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    path::Path,
    process,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

use fluxmail_engine::Engine;
use fluxmail_host::{CloudMailboxes, Keychain};
use fluxmail_proto::{Event, Failure, FailureKind, OutboxState, Query, Response};

use crate::ipc::{
    self, Call, Endpoint, GREETING_TIMEOUT, Greeting, Reply, VERSION, unavailable, write_line,
};

const DATABASE_FILE: &str = "mail.sqlite";

/// The app's own service is `FluxMail`; the two number their accounts apart.
const KEYCHAIN_SERVICE: &str = "FluxMail MCP";

/// How long the process stays after the last call, syncing meanwhile, so that
/// a conversation does not sign every account in again for each question.
const IDLE: Duration = Duration::from_secs(10 * 60);

/// Holds the engine over `dir` until nobody has asked for anything in a while.
/// Tells the process that started it, on standard output, how opening went.
pub(crate) fn run(dir: &Path) -> io::Result<()> {
    let opened = open(dir);
    let report = opened.as_ref().map(|_| ()).map_err(Clone::clone);
    write_line(&mut io::stdout(), &report)?;
    if let Ok((lock, service)) = opened {
        // Never unlocked here: the engine's threads run until the process
        // ends, and only then may the next one open the database.
        let _lock = ManuallyDrop::new(lock);
        service.wait_until_idle(IDLE);
        ipc::remove_endpoint(dir)?;
    }
    Ok(())
}

/// FluxMail's service, which signs in to Gmail and Outlook. As in the app, a
/// development build uses the real one unless it is given another.
fn sign_ins() -> Option<Arc<CloudMailboxes>> {
    let url = match option_env!("FLUXMAIL_CLOUD_URL") {
        Some(url) if !url.is_empty() => url,
        _ if cfg!(debug_assertions) => "https://cloud.fluxmail.cn",
        _ => return None,
    };
    // This program has no FluxMail account, and shares no mailbox.
    Some(Arc::new(CloudMailboxes::new(url, || Ok(None))))
}

fn open(dir: &Path) -> Result<(File, Arc<Service>), Failure> {
    let cannot = |error: io::Error| unavailable(format!("cannot use {}: {error}", dir.display()));
    ipc::create_dir(dir).map_err(cannot)?;
    // One engine per database. Waits for a process that is just stopping.
    let lock = File::create(dir.join("daemon.lock")).map_err(cannot)?;
    lock.lock().map_err(cannot)?;
    let engine = fluxmail_host::open(
        Some(&dir.join(DATABASE_FILE)),
        Keychain::system(KEYCHAIN_SERVICE),
        true,
        sign_ins(),
    )?;
    let service = serve(dir, engine).map_err(cannot)?;
    Ok((lock, service))
}

/// Serves `engine` to the processes that can read `dir`.
pub(crate) fn serve(dir: &Path, engine: Engine) -> io::Result<Arc<Service>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let token = ipc::random_token()?;
    let endpoint = Endpoint {
        port: listener.local_addr()?.port(),
        token: token.clone(),
        pid: process::id(),
    };
    let service = Arc::new(Service {
        engine,
        token,
        callers: Mutex::default(),
        changed: Condvar::new(),
    });
    let serving = Arc::clone(&service);
    thread::Builder::new()
        .name("fluxmail-accept".to_owned())
        .spawn(move || {
            for stream in listener.incoming() {
                let service = Arc::clone(&serving);
                let answered = stream.and_then(|stream| {
                    thread::Builder::new()
                        .name("fluxmail-call".to_owned())
                        .spawn(move || {
                            if let Err(error) = service.answer(stream) {
                                log::debug!("a caller went away: {error}");
                            }
                        })
                });
                if let Err(error) = answered {
                    log::warn!("cannot take a caller: {error}");
                }
            }
        })?;
    ipc::write_endpoint(dir, &endpoint)?;
    Ok(service)
}

/// Whether the engine sends a message that failed this way again by itself,
/// at a later sync.
pub(crate) fn is_retried(failure: &Failure) -> bool {
    matches!(
        failure.kind,
        FailureKind::Unavailable | FailureKind::RateLimited
    )
}

pub(crate) struct Service {
    engine: Engine,
    token: String,
    callers: Mutex<Callers>,
    changed: Condvar,
}

#[derive(Default)]
struct Callers {
    open: usize,
    /// How many there have been: one that came and went counts as activity.
    seen: u64,
    /// The process is stopping and takes nobody any more.
    closed: bool,
}

/// A caller being answered.
struct Caller<'a>(&'a Service);

impl Drop for Caller<'_> {
    fn drop(&mut self) {
        self.0.callers().open -= 1;
        self.0.changed.notify_all();
    }
}

impl Service {
    fn callers(&self) -> MutexGuard<'_, Callers> {
        self.callers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enter(&self) -> Option<Caller<'_>> {
        let mut callers = self.callers();
        if callers.closed {
            return None;
        }
        callers.open += 1;
        callers.seen += 1;
        self.changed.notify_all();
        Some(Caller(self))
    }

    /// Returns once nobody has called for `grace` and no mail waits to leave;
    /// takes no caller afterwards.
    pub(crate) fn wait_until_idle(&self, grace: Duration) {
        let mut callers = self.callers();
        loop {
            callers = self
                .changed
                .wait_while(callers, |callers| callers.open > 0)
                .unwrap_or_else(PoisonError::into_inner);
            let seen = callers.seen;
            let (next, waited) = self
                .changed
                .wait_timeout_while(callers, grace, |callers| callers.seen == seen)
                .unwrap_or_else(PoisonError::into_inner);
            callers = next;
            if waited.timed_out() && !self.has_unsent() {
                callers.closed = true;
                return;
            }
        }
    }

    fn has_unsent(&self) -> bool {
        match self.engine.query(Query::Outbox) {
            Ok(Response::Outbox(items)) => items.iter().any(|item| match &item.state {
                OutboxState::Queued | OutboxState::Working => true,
                OutboxState::Returned => false,
                OutboxState::Failed(failure) => is_retried(failure),
            }),
            Ok(_) => false,
            Err(error) => {
                log::warn!("cannot read the outbox: {error}");
                false
            }
        }
    }

    fn answer(&self, stream: TcpStream) -> io::Result<()> {
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(GREETING_TIMEOUT))?;
        let mut reader = BufReader::new(stream);
        let hello = ipc::read_hello(&mut reader)?;
        if hello.token != self.token {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if hello.version != VERSION {
            return write_line(reader.get_mut(), &Greeting::Version(VERSION.to_owned()));
        }
        let Some(_caller) = self.enter() else {
            return Ok(());
        };
        write_line(reader.get_mut(), &Greeting::Ready)?;
        let call = ipc::read_line(&mut reader)?;
        reader.get_ref().set_read_timeout(None)?;
        let reply = match call {
            Call::Query(query) => match self.engine.query(*query) {
                Ok(response) => Reply::Response(Box::new(response)),
                Err(error) => Reply::Failed(error.into()),
            },
            Call::Execute(command) => match self.engine.execute(*command) {
                Ok(()) => Reply::Done,
                Err(error) => Reply::Failed(error.into()),
            },
            Call::Events => return self.send_events(reader, hello.outbox_deltas),
        };
        write_line(reader.get_mut(), &reply)
    }

    /// Passes the events on until the caller hangs up.
    fn send_events(&self, mut reader: BufReader<TcpStream>, outbox_deltas: bool) -> io::Result<()> {
        let mut stream = reader.get_ref().try_clone()?;
        // Only readers that need snapshots pay for the read and the copies.
        let (events, mut legacy) = if outbox_deltas {
            (self.engine.subscribe(), None)
        } else {
            match self.engine.subscribe_with_outbox() {
                Ok((events, items)) => (events, Some(items.into())),
                Err(error) => return write_line(&mut stream, &Reply::Failed(error.into())),
            }
        };
        write_line(&mut stream, &Reply::Done)?;
        let subscription = events.clone();
        thread::scope(|scope| {
            scope.spawn(move || {
                // Nothing more is said here: this returns when it hangs up.
                let hung_up = reader.read(&mut [0]);
                log::debug!("an event connection ended: {hung_up:?}");
                subscription.close();
            });
            let sent = loop {
                let Ok(mut event) = events.recv_blocking() else {
                    break Ok(());
                };
                if let Some(items) = &mut legacy
                    && matches!(
                        event,
                        Event::OutboxChanged(_)
                            | Event::OutboxUpserted(_)
                            | Event::OutboxRemoved { .. }
                    )
                {
                    event.apply_outbox(items);
                    event = Event::OutboxChanged(items.iter().cloned().collect());
                }
                if let Err(error) = write_line(&mut stream, &event) {
                    break Err(error);
                }
            };
            // Lets the thread above return when writing failed first.
            if let Err(error) = stream.shutdown(Shutdown::Both) {
                log::debug!("the event connection was already closed: {error}");
            }
            sent
        })
    }
}
