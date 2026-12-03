//! A scripted SMTP server on 127.0.0.1 for the tests: it answers exactly the
//! commands a test lists, in order, and reports any deviation.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::Duration;

use fluxmail_net::{Network, NetworkConfig};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};

/// How long the server waits for the client before it gives up: a test that
/// hangs fails instead.
const PATIENCE: Duration = Duration::from_secs(10);

/// One thing the server does, in script order.
pub(crate) enum Step {
    /// The client's next line must be `command`. The server answers
    /// `reply` (nothing when it is empty).
    Expect { command: String, reply: String },
    /// The client's next lines must be `commands`, all of them, before the
    /// server says anything: a client that waits for an answer in between
    /// has not pipelined, and the script hangs. Then the server answers
    /// `reply`.
    ExpectAll {
        commands: Vec<String>,
        reply: String,
    },
    /// The client sends the text of a `DATA` command, up to the line that
    /// holds a dot alone. The server keeps it as it came (dot-stuffed) and
    /// answers `reply`.
    Data { reply: String },
    /// The client sends `BDAT <n>` (with ` LAST` or without) and `n` bytes.
    /// The server keeps the bytes as one body and answers `reply`.
    Bdat { reply: String },
    /// Sends `text` without being asked.
    Send(String),
    /// Tells a thread of the test that the script got this far.
    Notify(Sender<()>),
    /// Waits before the next step.
    Pause(Duration),
    /// Starts TLS on the connection (after answering `STARTTLS`).
    Upgrade,
    /// Closes the connection without a word.
    Hangup,
}

pub(crate) fn expect(command: &str, reply: &str) -> Step {
    Step::Expect {
        command: command.to_owned(),
        reply: reply.to_owned(),
    }
}

pub(crate) fn expect_all(commands: &[&str], reply: &str) -> Step {
    Step::ExpectAll {
        commands: commands.iter().map(|c| (*c).to_owned()).collect(),
        reply: reply.to_owned(),
    }
}

pub(crate) fn data(reply: &str) -> Step {
    Step::Data {
        reply: reply.to_owned(),
    }
}

pub(crate) fn bdat(reply: &str) -> Step {
    Step::Bdat {
        reply: reply.to_owned(),
    }
}

/// How the server's socket starts out.
pub(crate) enum Transport {
    /// No encryption, ever.
    Plain,
    /// TLS from the first byte.
    ImplicitTls(Arc<ServerConfig>),
    /// Plain until a [`Step::Upgrade`].
    StartTls(Arc<ServerConfig>),
}

/// What the client sent, as the server saw it.
#[derive(Debug, Default)]
pub(crate) struct Transcript {
    /// Every command line, in order, without its line break.
    pub(crate) commands: Vec<String>,
    /// The message texts: `DATA` bodies as sent (dot-stuffed, without the
    /// line that ends them) and `BDAT` chunks.
    pub(crate) bodies: Vec<Vec<u8>>,
}

/// A port taken, before the script that will serve it is known.
pub(crate) struct Listener {
    listener: TcpListener,
}

impl Listener {
    pub(crate) fn bind() -> Self {
        Self {
            listener: TcpListener::bind("127.0.0.1:0").unwrap(),
        }
    }

    pub(crate) fn port(&self) -> u16 {
        self.listener.local_addr().unwrap().port()
    }

    /// Serves one connection: sends `greeting` (nothing when empty), then
    /// follows `steps`.
    pub(crate) fn serve(
        self,
        transport: Transport,
        greeting: &str,
        steps: Vec<Step>,
    ) -> FakeServer {
        let greeting = greeting.to_owned();
        let port = self.port();
        let thread = std::thread::spawn(move || serve(&self.listener, transport, &greeting, steps));
        FakeServer { port, thread }
    }
}

pub(crate) struct FakeServer {
    port: u16,
    thread: JoinHandle<Result<Transcript, String>>,
}

impl FakeServer {
    /// Listens on an ephemeral port and serves one connection.
    pub(crate) fn start(transport: Transport, greeting: &str, steps: Vec<Step>) -> Self {
        Listener::bind().serve(transport, greeting, steps)
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// Waits for the client to hang up and returns what it sent. Fails the
    /// test if the client deviated from the script, or left it unfinished.
    pub(crate) fn finish(self) -> Transcript {
        self.thread.join().unwrap().unwrap()
    }
}

/// A self-signed certificate for `name`: the network that trusts it as an
/// authority, and the server configuration that presents it.
pub(crate) fn self_signed(name: &str) -> (Network, Arc<ServerConfig>) {
    let (der, server) = self_signed_server(name);
    let network = Network::new();
    network.configure(NetworkConfig {
        authorities: vec![der],
        ..NetworkConfig::default()
    });
    (network, server)
}

/// A server configuration presenting a self-signed certificate for `name`,
/// and that certificate (DER), which nothing trusts.
pub(crate) fn self_signed_server(name: &str) -> (Vec<u8>, Arc<ServerConfig>) {
    server_config(name, None)
}

/// A client certificate (DER) and its private key (PEM, PKCS #8).
pub(crate) fn client_identity() -> (Vec<u8>, String) {
    let certified =
        rcgen::generate_simple_self_signed(vec!["client.example.test".to_owned()]).unwrap();
    (
        certified.cert.der().to_vec(),
        certified.signing_key.serialize_pem(),
    )
}

/// Like [`self_signed_server`], but the server ends the handshake of a client
/// that does not present `client` (DER).
pub(crate) fn self_signed_server_asking_for(
    name: &str,
    client: &[u8],
) -> (Vec<u8>, Arc<ServerConfig>) {
    server_config(name, Some(client))
}

fn server_config(name: &str, client: Option<&[u8]>) -> (Vec<u8>, Arc<ServerConfig>) {
    let certified = rcgen::generate_simple_self_signed(vec![name.to_owned()]).unwrap();
    let cert = certified.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .unwrap();
    let builder = match client {
        Some(client) => {
            let mut roots = RootCertStore::empty();
            roots.add(CertificateDer::from(client.to_vec())).unwrap();
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .unwrap();
            builder.with_client_cert_verifier(verifier)
        }
        None => builder.with_no_client_auth(),
    };
    let server = builder.with_single_cert(vec![cert.clone()], key).unwrap();
    (cert.to_vec(), Arc::new(server))
}

enum Wire {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ServerConnection, TcpStream>>),
}

impl Wire {
    fn tls(config: &Arc<ServerConfig>, tcp: TcpStream) -> Result<Self, String> {
        let connection = ServerConnection::new(Arc::clone(config)).map_err(|e| e.to_string())?;
        Ok(Self::Tls(Box::new(StreamOwned::new(connection, tcp))))
    }
}

impl Read for Wire {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buf),
            Self::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Wire {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(buf),
            Self::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

fn serve(
    listener: &TcpListener,
    transport: Transport,
    greeting: &str,
    steps: Vec<Step>,
) -> Result<Transcript, String> {
    let (tcp, _) = listener.accept().map_err(|e| e.to_string())?;
    tcp.set_read_timeout(Some(PATIENCE))
        .map_err(|e| e.to_string())?;
    let wire = match &transport {
        Transport::ImplicitTls(config) => Wire::tls(config, tcp)?,
        Transport::StartTls(_) | Transport::Plain => Wire::Plain(tcp),
    };
    let mut reader = BufReader::new(wire);
    if !greeting.is_empty() {
        send(&mut reader, greeting)?;
    }

    let mut transcript = Transcript::default();
    for step in steps {
        match step {
            Step::Hangup => return Ok(transcript),
            Step::Upgrade => {
                let Transport::StartTls(config) = &transport else {
                    return Err("Upgrade needs a StartTls transport".to_owned());
                };
                if !reader.buffer().is_empty() {
                    return Err("the client sent data ahead of the TLS handshake".to_owned());
                }
                let Wire::Plain(tcp) = reader.into_inner() else {
                    return Err("the connection is already encrypted".to_owned());
                };
                reader = BufReader::new(Wire::tls(config, tcp)?);
            }
            Step::Expect { command, reply } => {
                command_line(&mut reader, &mut transcript, &command)?;
                send(&mut reader, &reply)?;
            }
            Step::ExpectAll { commands, reply } => {
                for command in &commands {
                    command_line(&mut reader, &mut transcript, command)?;
                }
                send(&mut reader, &reply)?;
            }
            Step::Data { reply } => {
                let mut body = Vec::new();
                loop {
                    let line = read_raw_line(&mut reader)?
                        .ok_or("the client hung up inside the message")?;
                    if line == b".\r\n" {
                        break;
                    }
                    body.extend_from_slice(&line);
                }
                transcript.bodies.push(body);
                send(&mut reader, &reply)?;
            }
            Step::Bdat { reply } => {
                let line = read_line(&mut reader)?
                    .ok_or_else(|| "the client hung up; expected BDAT".to_owned())?;
                transcript.commands.push(line.clone());
                let size = line
                    .strip_prefix("BDAT ")
                    .map(|rest| rest.strip_suffix(" LAST").unwrap_or(rest))
                    .and_then(|size| size.parse::<usize>().ok())
                    .ok_or_else(|| format!("expected BDAT <n> [LAST], got {line:?}"))?;
                let mut chunk = vec![0; size];
                reader
                    .read_exact(&mut chunk)
                    .map_err(|e| format!("the chunk was cut short: {e}"))?;
                transcript.bodies.push(chunk);
                send(&mut reader, &reply)?;
            }
            Step::Send(text) => send(&mut reader, &text)?,
            Step::Notify(sender) => sender
                .send(())
                .map_err(|_| "the test stopped listening".to_owned())?,
            Step::Pause(duration) => pause(duration),
        }
    }
    match read_line(&mut reader)? {
        None => Ok(transcript),
        Some(extra) => Err(format!("unexpected command after the script: {extra:?}")),
    }
}

/// Reads the client's next command and holds it against `expected`.
fn command_line(
    reader: &mut BufReader<Wire>,
    transcript: &mut Transcript,
    expected: &str,
) -> Result<(), String> {
    let line =
        read_line(reader)?.ok_or_else(|| format!("the client hung up; expected {expected:?}"))?;
    transcript.commands.push(line.clone());
    if line == expected {
        Ok(())
    } else {
        Err(format!("expected {expected:?}, got {line:?}"))
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "the scripted server is a thread of its own; waiting is the point"
)]
fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

fn send(reader: &mut BufReader<Wire>, text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let wire = reader.get_mut();
    wire.write_all(text.as_bytes())
        .and_then(|()| wire.flush())
        .map_err(|e| format!("the client is gone: {e}"))
}

/// The next line without its line break; `None` once the client has hung
/// up (TLS peers that skip `close_notify` count).
fn read_line(reader: &mut BufReader<Wire>) -> Result<Option<String>, String> {
    Ok(read_raw_line(reader)?.map(|line| {
        String::from_utf8_lossy(&line)
            .trim_end_matches(['\r', '\n'])
            .to_owned()
    }))
}

/// The next line as it came, line break included.
fn read_raw_line(reader: &mut BufReader<Wire>) -> Result<Option<Vec<u8>>, String> {
    let mut line = Vec::new();
    match reader.read_until(b'\n', &mut line) {
        Ok(0) => Ok(None),
        Ok(_) => Ok(Some(line)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(format!("reading from the client failed: {error}")),
    }
}
