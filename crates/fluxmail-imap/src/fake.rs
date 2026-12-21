//! A scripted IMAP server on 127.0.0.1 for the tests: it answers exactly the
//! commands a test lists, in order, and reports any deviation.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::Duration;

use fluxmail_net::{Network, NetworkConfig, Transport as ClientTransport};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};

use crate::deflate::Deflate;

/// How long the server waits for the client before it gives up: a test that
/// hangs fails instead.
const PATIENCE: Duration = Duration::from_secs(10);

/// One thing the server does, in script order.
pub(crate) enum Step {
    /// The client's next line must be `command` (its tag is not compared).
    /// The server answers `reply`, in which `<TAG>` stands for the command's
    /// tag. A reply that starts with `+` is a continuation request: the
    /// client's next line is a continuation too and has no tag. A line
    /// without a space is taken whole, as `DONE` is.
    Expect { command: String, reply: String },
    /// Sends `text` without being asked: news the server volunteers.
    Send(String),
    /// Tells a thread of the test that the script got this far.
    Notify(Sender<()>),
    /// Waits before the next step: news that arrives late.
    Pause(Duration),
    /// Fails the script unless the client has sent nothing beyond the
    /// commands read so far: it waits for answers before it sends more.
    Drained,
    /// Sends `line` every `every` until the client sends something of its
    /// own, then goes on. Fails the script when `limit` lines went out
    /// without a word from the client.
    Chatter {
        line: String,
        every: Duration,
        limit: usize,
    },
    /// Starts TLS on the connection (after answering `STARTTLS`).
    Upgrade,
    /// Compresses the connection in both directions (after answering
    /// `COMPRESS DEFLATE`).
    Compress,
    /// Closes the connection without a word.
    Hangup,
    /// From here on the server plays one that enabled UIDONLY (RFC 9586): a
    /// command that takes message numbers is answered `BAD [UIDREQUIRED]`
    /// without using up its turn in the script, and the script fails once
    /// it ends.
    RequireUids,
}

pub(crate) fn expect(command: &str, reply: &str) -> Step {
    Step::Expect {
        command: command.to_owned(),
        reply: reply.to_owned(),
    }
}

/// An IMAP literal: `{length}` CRLF `text`.
pub(crate) fn literal(text: &str) -> String {
    format!("{{{}}}\r\n{text}", text.len())
}

/// How the server's socket starts out.
pub(crate) enum Transport {
    Plain,
    /// TLS from the first byte.
    ImplicitTls(Arc<ServerConfig>),
    /// Plain until a [`Step::Upgrade`].
    StartTls(Arc<ServerConfig>),
}

pub(crate) struct FakeServer {
    address: SocketAddr,
    thread: JoinHandle<Result<Vec<String>, String>>,
}

impl FakeServer {
    /// Listens on an ephemeral port and serves one connection: sends
    /// `greeting` (nothing when empty), then follows `steps`.
    pub(crate) fn start(transport: Transport, greeting: &str, steps: Vec<Step>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let greeting = greeting.to_owned();
        let thread = std::thread::spawn(move || serve(&listener, transport, &greeting, steps));
        Self { address, thread }
    }

    pub(crate) fn port(&self) -> u16 {
        self.address.port()
    }

    /// A plain connection to the server, for tests that skip the connector.
    pub(crate) fn connect(&self) -> ClientTransport {
        let tcp = TcpStream::connect(self.address).unwrap();
        tcp.set_read_timeout(Some(PATIENCE)).unwrap();
        ClientTransport::plain(tcp)
    }

    /// [`connect`](Self::connect) with `timeout` as the connection's read
    /// timeout, for tests of what a wait does to it.
    pub(crate) fn connect_with_io_timeout(&self, timeout: Duration) -> ClientTransport {
        let tcp = TcpStream::connect(self.address).unwrap();
        tcp.set_read_timeout(Some(timeout)).unwrap();
        ClientTransport::plain(tcp)
    }

    /// Waits for the client to hang up and returns the commands it sent,
    /// without tags. Fails the test if the client deviated from the script,
    /// or left it unfinished.
    pub(crate) fn finish(self) -> Vec<String> {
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
    Compressed(Box<Compressed>),
}

/// A connection under COMPRESS=DEFLATE.
struct Compressed {
    deflate: Deflate,
    inner: Wire,
}

impl Wire {
    fn tls(config: &Arc<ServerConfig>, tcp: TcpStream) -> Result<Self, String> {
        let connection = ServerConnection::new(Arc::clone(config)).map_err(|e| e.to_string())?;
        Ok(Self::Tls(Box::new(StreamOwned::new(connection, tcp))))
    }

    fn tcp(&self) -> &TcpStream {
        match self {
            Self::Plain(tcp) => tcp,
            Self::Tls(stream) => stream.get_ref(),
            Self::Compressed(compressed) => compressed.inner.tcp(),
        }
    }
}

impl Read for Wire {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buf),
            Self::Tls(stream) => stream.read(buf),
            Self::Compressed(compressed) => compressed.deflate.read(&mut compressed.inner, buf),
        }
    }
}

impl Write for Wire {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(buf),
            Self::Tls(stream) => stream.write(buf),
            Self::Compressed(compressed) => compressed.deflate.write(&mut compressed.inner, buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
            Self::Compressed(compressed) => compressed.deflate.flush(&mut compressed.inner),
        }
    }
}

fn serve(
    listener: &TcpListener,
    transport: Transport,
    greeting: &str,
    steps: Vec<Step>,
) -> Result<Vec<String>, String> {
    let (tcp, _) = listener.accept().map_err(|e| e.to_string())?;
    tcp.set_read_timeout(Some(PATIENCE))
        .map_err(|e| e.to_string())?;
    let wire = match &transport {
        Transport::ImplicitTls(config) => Wire::tls(config, tcp)?,
        Transport::Plain | Transport::StartTls(_) => Wire::Plain(tcp),
    };
    let mut reader = BufReader::new(wire);
    if !greeting.is_empty() {
        send(&mut reader, greeting)?;
    }

    let mut received = Vec::new();
    let mut tag = String::new();
    let mut continuation = false;
    let mut require_uids = false;
    let mut numbered: Option<String> = None;
    for step in steps {
        match step {
            Step::Hangup => return outcome(received, numbered),
            Step::RequireUids => require_uids = true,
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
            Step::Compress => {
                if !reader.buffer().is_empty() {
                    return Err("the client sent data ahead of the compression".to_owned());
                }
                reader = BufReader::new(Wire::Compressed(Box::new(Compressed {
                    deflate: Deflate::new(&[]),
                    inner: reader.into_inner(),
                })));
            }
            Step::Expect { command, reply } => {
                let sent = loop {
                    let line = read_line(&mut reader)?
                        .ok_or_else(|| format!("the client hung up; expected {command:?}"))?;
                    let sent = match line.split_once(' ') {
                        _ if continuation => line.as_str(),
                        Some((line_tag, sent)) => {
                            tag = line_tag.to_owned();
                            sent
                        }
                        None => line.as_str(),
                    };
                    if require_uids && !continuation && takes_numbers(sent) {
                        numbered.get_or_insert_with(|| sent.to_owned());
                        send(
                            &mut reader,
                            &format!(
                                "{tag} BAD [UIDREQUIRED] Message numbers are not allowed once \
UIDONLY is enabled\r\n"
                            ),
                        )?;
                        continue;
                    }
                    break sent.to_owned();
                };
                received.push(sent.clone());
                if sent != command {
                    return Err(format!("expected {command:?}, got {sent:?}"));
                }
                continuation = reply.starts_with('+');
                send(&mut reader, &reply.replace("<TAG>", &tag))?;
            }
            Step::Send(text) => send(&mut reader, &text.replace("<TAG>", &tag))?,
            Step::Notify(sender) => sender
                .send(())
                .map_err(|_| "the test stopped listening".to_owned())?,
            Step::Pause(duration) => pause(duration),
            Step::Drained => drained(&reader)?,
            Step::Chatter { line, every, limit } => {
                chatter(&mut reader, &line, every, limit)?;
            }
        }
    }
    match read_line(&mut reader)? {
        None => outcome(received, numbered),
        Some(extra) => Err(format!("unexpected command after the script: {extra:?}")),
    }
}

/// What a script that ran to its end returns: the commands the client sent,
/// unless one of them used message numbers after [`Step::RequireUids`].
fn outcome(received: Vec<String>, numbered: Option<String>) -> Result<Vec<String>, String> {
    match numbered {
        None => Ok(received),
        Some(command) => Err(format!(
            "the client used message numbers under UIDONLY: {command:?}"
        )),
    }
}

/// Whether `command` is one that takes message numbers, which UIDONLY
/// forbids (RFC 9586 sections 3.2 and 3.8): the `UID` forms are fine.
fn takes_numbers(command: &str) -> bool {
    let verb = command.split(' ').next().unwrap_or_default();
    ["FETCH", "STORE", "COPY", "MOVE", "SEARCH", "SORT", "THREAD"]
        .iter()
        .any(|numbered| verb.eq_ignore_ascii_case(numbered))
}

#[expect(
    clippy::disallowed_methods,
    reason = "the scripted server is a thread of its own; waiting is the point"
)]
fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

/// Whether nothing the client sent waits to be read, in the buffer or on
/// the socket.
fn drained(reader: &BufReader<Wire>) -> Result<(), String> {
    let ahead = || "the client sent more before it was answered".to_owned();
    if !reader.buffer().is_empty() {
        return Err(ahead());
    }
    let tcp = reader.get_ref().tcp();
    tcp.set_nonblocking(true).map_err(|e| e.to_string())?;
    let peeked = tcp.peek(&mut [0; 1]);
    tcp.set_nonblocking(false).map_err(|e| e.to_string())?;
    match peeked {
        Ok(0) => Ok(()),
        Ok(_) => Err(ahead()),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
        Err(error) => Err(format!("reading from the client failed: {error}")),
    }
}

fn send(reader: &mut BufReader<Wire>, text: &str) -> Result<(), String> {
    let wire = reader.get_mut();
    wire.write_all(text.as_bytes())
        .and_then(|()| wire.flush())
        .map_err(|e| format!("the client is gone: {e}"))
}

/// Sends `line` every `every` while the client says nothing, up to `limit`
/// lines; returns as soon as the client has sent something (left unread).
fn chatter(
    reader: &mut BufReader<Wire>,
    line: &str,
    every: Duration,
    limit: usize,
) -> Result<(), String> {
    let set_timeout = |reader: &BufReader<Wire>, timeout| {
        reader
            .get_ref()
            .tcp()
            .set_read_timeout(Some(timeout))
            .map_err(|e| e.to_string())
    };
    set_timeout(reader, every)?;
    let mut sent = 0;
    loop {
        let spoke = match reader.fill_buf() {
            Ok(buffered) => Ok(!buffered.is_empty()),
            Err(error) => Err(error),
        };
        match spoke {
            Ok(true) => break,
            Ok(false) => return Err("the client hung up while the server was talking".to_owned()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if sent == limit {
                    return Err(format!("the client said nothing after {limit} lines"));
                }
                send(reader, line)?;
                sent += 1;
            }
            Err(error) => return Err(format!("reading from the client failed: {error}")),
        }
    }
    set_timeout(reader, PATIENCE)
}

/// The next line without its line break; `None` once the client has hung
/// up (TLS peers that skip `close_notify` count).
fn read_line(reader: &mut BufReader<Wire>) -> Result<Option<String>, String> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => Ok(None),
        Ok(_) => Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned())),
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
