//! A scripted ManageSieve server on 127.0.0.1 for the tests: it answers
//! exactly the commands a test lists, in order, and reports any deviation.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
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
    /// The client's next command must be `command`, without its closing line
    /// break; literals are part of it, byte for byte. The server answers
    /// `reply` (nothing when empty).
    Expect { command: String, reply: Vec<u8> },
    /// Sends `text` without being asked.
    Send(String),
    /// Tells a thread of the test that the script got this far.
    Notify(Sender<()>),
    /// Starts TLS on the connection (after answering `STARTTLS`).
    Upgrade,
    /// Closes the connection without a word.
    Hangup,
}

pub(crate) fn expect(command: &str, reply: &str) -> Step {
    expect_bytes(command, reply.as_bytes())
}

/// [`expect`] for a reply that is not text: bytes a script may contain.
pub(crate) fn expect_bytes(command: &str, reply: &[u8]) -> Step {
    Step::Expect {
        command: command.to_owned(),
        reply: reply.to_vec(),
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

pub(crate) struct FakeServer {
    address: SocketAddr,
    thread: JoinHandle<Result<Vec<String>, String>>,
}

/// A listening socket whose port is known before the script is: for tests
/// whose commands contain the port.
pub(crate) struct Bound {
    listener: TcpListener,
    address: SocketAddr,
}

impl Bound {
    pub(crate) fn port(&self) -> u16 {
        self.address.port()
    }

    /// Serves one connection: sends `greeting`, then follows `steps`.
    pub(crate) fn serve(
        self,
        transport: Transport,
        greeting: &str,
        steps: Vec<Step>,
    ) -> FakeServer {
        let greeting = greeting.to_owned();
        let Self { listener, address } = self;
        let thread = std::thread::spawn(move || serve(&listener, transport, &greeting, steps));
        FakeServer { address, thread }
    }
}

impl FakeServer {
    /// Listens on an ephemeral port.
    pub(crate) fn bind() -> Bound {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        Bound { listener, address }
    }

    /// Listens on an ephemeral port and serves one connection: sends
    /// `greeting`, then follows `steps`.
    pub(crate) fn start(transport: Transport, greeting: &str, steps: Vec<Step>) -> Self {
        Self::bind().serve(transport, greeting, steps)
    }

    pub(crate) fn port(&self) -> u16 {
        self.address.port()
    }

    /// Waits for the client to hang up and returns the commands it sent,
    /// without their line breaks. Fails the test if the client deviated from
    /// the script, or left it unfinished.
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
) -> Result<Vec<String>, String> {
    let (tcp, _) = listener.accept().map_err(|e| e.to_string())?;
    tcp.set_read_timeout(Some(PATIENCE))
        .map_err(|e| e.to_string())?;
    let wire = match &transport {
        Transport::ImplicitTls(config) => Wire::tls(config, tcp)?,
        Transport::StartTls(_) | Transport::Plain => Wire::Plain(tcp),
    };
    let mut reader = BufReader::new(wire);
    if !greeting.is_empty() {
        send(&mut reader, greeting.as_bytes())?;
    }

    let mut received = Vec::new();
    for step in steps {
        match step {
            Step::Hangup => return Ok(received),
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
                let sent = read_command(&mut reader)?
                    .ok_or_else(|| format!("the client hung up; expected {command:?}"))?;
                let sent = String::from_utf8_lossy(&sent).into_owned();
                received.push(sent.clone());
                if sent != command {
                    return Err(format!("expected {command:?}, got {sent:?}"));
                }
                if !reply.is_empty() {
                    send(&mut reader, &reply)?;
                }
            }
            Step::Send(text) => send(&mut reader, text.as_bytes())?,
            Step::Notify(sender) => sender
                .send(())
                .map_err(|_| "the test stopped listening".to_owned())?,
        }
    }
    match read_command(&mut reader)? {
        None => Ok(received),
        Some(extra) => Err(format!(
            "unexpected command after the script: {:?}",
            String::from_utf8_lossy(&extra)
        )),
    }
}

fn send(reader: &mut BufReader<Wire>, bytes: &[u8]) -> Result<(), String> {
    let wire = reader.get_mut();
    wire.write_all(bytes)
        .and_then(|()| wire.flush())
        .map_err(|e| format!("the client is gone: {e}"))
}

/// The length of the literal a line announces (`{n+}` at its end).
fn literal_length(line: &[u8]) -> Option<usize> {
    let line = line.strip_suffix(b"+}")?;
    let open = line.iter().rposition(|byte| *byte == b'{')?;
    std::str::from_utf8(line.get(open + 1..)?)
        .ok()?
        .parse()
        .ok()
}

/// The next command without its closing line break, literals included;
/// `None` once the client has hung up (TLS peers that skip `close_notify`
/// count).
fn read_command(reader: &mut BufReader<Wire>) -> Result<Option<Vec<u8>>, String> {
    let mut command = Vec::new();
    loop {
        let start = command.len();
        match reader.read_until(b'\n', &mut command) {
            Ok(0) if command.is_empty() => return Ok(None),
            Ok(0) => return Err("the client hung up in the middle of a command".to_owned()),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(format!("reading from the client failed: {error}")),
        }
        let line = command.get(start..).unwrap_or_default();
        let line = line.strip_suffix(b"\r\n").unwrap_or(line);
        let Some(length) = literal_length(line) else {
            break;
        };
        let mut body = vec![0; length];
        reader
            .read_exact(&mut body)
            .map_err(|e| format!("reading a literal failed: {e}"))?;
        command.extend_from_slice(&body);
    }
    if command.ends_with(b"\r\n") {
        command.truncate(command.len() - 2);
    }
    Ok(Some(command))
}
