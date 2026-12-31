//! How this program's processes reach the one that holds the engine.
//!
//! An MCP host starts a server process per session, but one database takes one
//! engine: a second one could send queued mail twice. So the engine lives in a
//! background process ([`daemon`](crate::daemon)), started by whoever needs it
//! first, and the others ask it over a loopback socket in the engine's own
//! protocol, one JSON value per line. The socket's port and a random token are
//! in a file only this user can read.

use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Command as Program, Stdio},
    thread,
    time::Duration,
};

use fluxmail_proto::{Command, Event, Failure, FailureKind, Query, Response};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// Both ends speak the protocol of one build.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How long either end waits for the other to introduce itself.
pub(crate) const GREETING_TIMEOUT: Duration = Duration::from_secs(5);

const ENDPOINT_FILE: &str = "endpoint.json";

/// Where the background process listens and what it wants to hear.
#[derive(Serialize, Deserialize)]
pub(crate) struct Endpoint {
    pub(crate) port: u16,
    pub(crate) token: String,
    pub(crate) pid: u32,
}

/// The first line of a connection, from the caller.
#[derive(Serialize, Deserialize)]
pub(crate) struct Hello {
    pub(crate) version: String,
    pub(crate) token: String,
    /// Older readers stop at an unknown event, even in the same package
    /// version. They omit this field and only understand full snapshots.
    #[serde(default)]
    pub(crate) outbox_deltas: bool,
}

/// The answer to a [`Hello`]. A caller that got none was not heard, and may
/// call again; after [`Greeting::Ready`] its call may have been carried out.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Greeting {
    Ready,
    /// The process runs another version of this program.
    Version(String),
}

/// What a connection is for: one question, one change or the events from now on.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Call {
    Query(Box<Query>),
    Execute(Box<Command>),
    Events,
}

/// The answer to a [`Call`]. After [`Reply::Done`] to [`Call::Events`], every
/// line is an [`Event`].
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reply {
    Response(Box<Response>),
    Done,
    Failed(Failure),
}

pub(crate) fn unavailable(message: impl Into<String>) -> Failure {
    Failure::new(FailureKind::Unavailable, message)
}

/// Writes `value` as one line.
pub(crate) fn write_line(to: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    to.write_all(&line)?;
    to.flush()
}

/// Reads one line as a value; a stream that ended is an error.
pub(crate) fn read_line<T: DeserializeOwned>(from: &mut impl BufRead) -> io::Result<T> {
    let mut line = Vec::new();
    if from.read_until(b'\n', &mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_slice(&line)?)
}

/// A secret nobody can guess, in hexadecimal.
pub(crate) fn random_token() -> io::Result<String> {
    let mut secret = [0_u8; 32];
    getrandom::fill(&mut secret).map_err(io::Error::other)?;
    Ok(secret.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Creates the data directory for this user alone.
pub(crate) fn create_dir(dir: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

pub(crate) fn write_endpoint(dir: &Path, endpoint: &Endpoint) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    write_line(&mut options.open(dir.join(ENDPOINT_FILE))?, endpoint)
}

pub(crate) fn remove_endpoint(dir: &Path) -> io::Result<()> {
    fs::remove_file(dir.join(ENDPOINT_FILE))
}

/// The engine as the other processes see it.
pub(crate) struct Client {
    dir: PathBuf,
    /// Start the background process when none answers.
    launch: bool,
}

struct Connection {
    reader: BufReader<TcpStream>,
}

impl Client {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir, launch: true }
    }

    /// A client of an engine that already serves `dir`.
    #[cfg(test)]
    pub(crate) fn attached(dir: PathBuf) -> Self {
        Self { dir, launch: false }
    }

    pub(crate) fn query(&self, query: Query) -> Result<Response, Failure> {
        match self.call(&Call::Query(Box::new(query)))?.0 {
            Reply::Response(response) => Ok(*response),
            Reply::Failed(failure) => Err(failure),
            Reply::Done => Err(out_of_step()),
        }
    }

    pub(crate) fn execute(&self, command: Command) -> Result<(), Failure> {
        match self.call(&Call::Execute(Box::new(command)))?.0 {
            Reply::Done => Ok(()),
            Reply::Failed(failure) => Err(failure),
            Reply::Response(_) => Err(out_of_step()),
        }
    }

    /// The events after this call, in the order the engine applied them.
    pub(crate) fn events(&self) -> Result<Events, Failure> {
        let (reply, connection) = self.call(&Call::Events)?;
        match reply {
            Reply::Done => Events::read(connection).map_err(lost),
            Reply::Failed(failure) => Err(failure),
            Reply::Response(_) => Err(out_of_step()),
        }
    }

    fn call(&self, call: &Call) -> Result<(Reply, Connection), Failure> {
        let mut connection = self.connect()?;
        write_line(connection.reader.get_mut(), call).map_err(lost)?;
        let reply = read_line(&mut connection.reader).map_err(lost)?;
        Ok((reply, connection))
    }

    fn connect(&self) -> Result<Connection, Failure> {
        if let Some(connection) = self.attempt()? {
            return Ok(connection);
        }
        if !self.launch {
            return Err(unavailable("the mail engine is not running"));
        }
        create_dir(&self.dir).map_err(|error| cannot_start(&error))?;
        // One process starts the engine; the others wait for it here.
        let lock = File::create(self.dir.join("start.lock"))
            .and_then(|file| file.lock().map(|()| file))
            .map_err(|error| cannot_start(&error))?;
        if let Some(connection) = self.attempt()? {
            return Ok(connection);
        }
        self.start()?;
        drop(lock);
        self.attempt()?
            .ok_or_else(|| unavailable("the mail engine stopped right after it started"))
    }

    /// A connection that was greeted; `None` when nobody serves the directory.
    fn attempt(&self) -> Result<Option<Connection>, Failure> {
        let Ok(text) = fs::read(self.dir.join(ENDPOINT_FILE)) else {
            return Ok(None);
        };
        let Ok(endpoint) = serde_json::from_slice::<Endpoint>(&text) else {
            return Ok(None);
        };
        match greet(&endpoint) {
            Ok((Greeting::Ready, connection)) => Ok(Some(connection)),
            Ok((Greeting::Version(version), _)) => Err(Failure::new(
                FailureKind::Conflict,
                format!(
                    "fluxmail-mcp {version} is still running in the background (process {}), and \
                     this is {VERSION}: close the sessions that use it, or end that process",
                    endpoint.pid
                ),
            )),
            // A stopped process left its file behind, or is stopping now.
            Err(_) => Ok(None),
        }
    }

    /// Starts the background process and returns once it serves.
    fn start(&self) -> Result<(), Failure> {
        let program = std::env::current_exe().map_err(|error| cannot_start(&error))?;
        let log =
            File::create(self.dir.join("daemon.log")).map_err(|error| cannot_start(&error))?;
        let mut command = Program::new(program);
        command
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(log);
        // It outlives the session that started it: neither the terminal's
        // Ctrl-C nor a host that ends its server's process group reaches it.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|error| cannot_start(&error))?;
        let started = child
            .stdout
            .take()
            .ok_or_else(|| unavailable("the mail engine's process has no output"))
            .and_then(|output| {
                read_line::<Result<(), Failure>>(&mut BufReader::new(output)).map_err(|_| {
                    unavailable(format!(
                        "the mail engine did not start; see {}",
                        self.dir.join("daemon.log").display()
                    ))
                })
            });
        // Collects its exit status, should it end while this process runs.
        thread::spawn(move || child.wait());
        started?
    }
}

fn greet(endpoint: &Endpoint) -> io::Result<(Greeting, Connection)> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port));
    let mut stream = TcpStream::connect_timeout(&address, GREETING_TIMEOUT)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(GREETING_TIMEOUT))?;
    write_line(
        &mut stream,
        &Hello {
            version: VERSION.to_owned(),
            token: endpoint.token.clone(),
            outbox_deltas: true,
        },
    )?;
    let mut reader = BufReader::new(stream);
    let greeting = read_line(&mut reader)?;
    // The engine bounds how long an answer takes.
    reader.get_ref().set_read_timeout(None)?;
    Ok((greeting, Connection { reader }))
}

fn cannot_start(error: &io::Error) -> Failure {
    unavailable(format!("cannot start the mail engine: {error}"))
}

fn lost(error: io::Error) -> Failure {
    unavailable(format!(
        "lost the connection to the mail engine; the request may have been carried out: {error}"
    ))
}

fn out_of_step() -> Failure {
    Failure::new(
        FailureKind::Internal,
        "the mail engine gave another kind of answer than was asked for",
    )
}

/// The engine's events, read until this is dropped.
pub(crate) struct Events {
    receiver: UnboundedReceiver<Event>,
    stream: TcpStream,
}

impl Events {
    fn read(connection: Connection) -> io::Result<Self> {
        let mut reader = connection.reader;
        let stream = reader.get_ref().try_clone()?;
        let (sender, receiver) = unbounded_channel();
        thread::Builder::new()
            .name("fluxmail-events".to_owned())
            .spawn(move || {
                while let Ok(event) = read_line(&mut reader) {
                    if sender.send(event).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { receiver, stream })
    }

    /// The next event; `None` once the engine is gone.
    pub(crate) async fn next(&mut self) -> Option<Event> {
        self.receiver.recv().await
    }

    /// [`next`](Self::next), for a caller outside the async runtime.
    pub(crate) fn next_blocking(&mut self) -> Option<Event> {
        self.receiver.blocking_recv()
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        // Ends the reading thread here and the subscription over there.
        if let Err(error) = self.stream.shutdown(Shutdown::Both) {
            log::debug!("the event connection was already closed: {error}");
        }
    }
}

/// Reads the [`Hello`] of a caller that may be anyone on this machine.
pub(crate) fn read_hello(reader: &mut BufReader<TcpStream>) -> io::Result<Hello> {
    const LIMIT: u64 = 1024;
    read_line(&mut reader.take(LIMIT))
}
