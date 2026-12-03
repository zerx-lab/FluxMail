//! A scripted LDAP server on 127.0.0.1 for the tests: it expects exactly the
//! messages a test lists, byte for byte and in order, answers each with the
//! messages the test gives, and reports any deviation.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use fluxmail_net::{Network, NetworkConfig};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

/// How long the server waits for the client before it gives up: a test that
/// hangs fails instead.
const PATIENCE: Duration = Duration::from_secs(10);

/// One thing the server does, in script order.
pub(crate) enum Step {
    /// The client's next message must be `request`. The server then sends
    /// each of `replies`.
    Expect {
        request: Vec<u8>,
        replies: Vec<Vec<u8>>,
    },
    /// Sends `bytes` without being asked.
    Send(Vec<u8>),
    /// Starts TLS on the connection (after answering the StartTLS request).
    Upgrade,
}

pub(crate) fn expect(request: Vec<u8>, replies: Vec<Vec<u8>>) -> Step {
    Step::Expect { request, replies }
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
    thread: JoinHandle<Result<Vec<Vec<u8>>, String>>,
}

impl FakeServer {
    /// Listens on an ephemeral port and serves one connection.
    pub(crate) fn start(transport: Transport, steps: Vec<Step>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let thread = std::thread::spawn(move || serve(&listener, &transport, steps));
        Self { address, thread }
    }

    pub(crate) fn port(&self) -> u16 {
        self.address.port()
    }

    /// Waits for the client to hang up and returns the messages it sent.
    /// Fails the test if the client deviated from the script or left it
    /// unfinished.
    pub(crate) fn finish(self) -> Vec<Vec<u8>> {
        self.thread.join().unwrap().unwrap()
    }
}

/// A self-signed certificate for `name`: the network that trusts it as an
/// authority, and the server configuration that presents it.
pub(crate) fn self_signed(name: &str) -> (Network, Arc<ServerConfig>) {
    let certified = rcgen::generate_simple_self_signed(vec![name.to_owned()]).unwrap();
    let cert = certified.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)
        .unwrap();
    let network = Network::new();
    network.configure(NetworkConfig {
        authorities: vec![cert.to_vec()],
        ..NetworkConfig::default()
    });
    (network, Arc::new(server))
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
    transport: &Transport,
    steps: Vec<Step>,
) -> Result<Vec<Vec<u8>>, String> {
    let (tcp, _) = listener.accept().map_err(|e| e.to_string())?;
    tcp.set_read_timeout(Some(PATIENCE))
        .map_err(|e| e.to_string())?;
    let mut wire = match transport {
        Transport::ImplicitTls(config) => Wire::tls(config, tcp)?,
        Transport::StartTls(_) | Transport::Plain => Wire::Plain(tcp),
    };
    let mut received = Vec::new();
    for step in steps {
        match step {
            Step::Upgrade => {
                let Transport::StartTls(config) = transport else {
                    return Err("Upgrade needs a StartTls transport".to_owned());
                };
                let Wire::Plain(tcp) = wire else {
                    return Err("the connection is already encrypted".to_owned());
                };
                wire = Wire::tls(config, tcp)?;
            }
            Step::Expect { request, replies } => {
                let sent = read_message(&mut wire)?
                    .ok_or_else(|| format!("the client hung up; expected {request:02x?}"))?;
                received.push(sent.clone());
                if sent != request {
                    return Err(format!("expected {request:02x?}, got {sent:02x?}"));
                }
                for reply in replies {
                    send(&mut wire, &reply)?;
                }
            }
            Step::Send(bytes) => send(&mut wire, &bytes)?,
        }
    }
    match read_message(&mut wire)? {
        None => Ok(received),
        Some(extra) => Err(format!("unexpected message after the script: {extra:02x?}")),
    }
}

fn send(wire: &mut Wire, bytes: &[u8]) -> Result<(), String> {
    wire.write_all(bytes)
        .and_then(|()| wire.flush())
        .map_err(|e| format!("the client is gone: {e}"))
}

/// The next whole message; `None` once the client has hung up (TLS peers
/// that skip `close_notify` count).
fn read_message(wire: &mut Wire) -> Result<Option<Vec<u8>>, String> {
    let mut head = [0_u8; 2];
    match wire.read_exact(&mut head) {
        Ok(()) => {}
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
    let mut message = head.to_vec();
    let length = if head[1] & 0x80 == 0 {
        usize::from(head[1])
    } else {
        let mut octets = vec![0_u8; usize::from(head[1] & 0x7f)];
        wire.read_exact(&mut octets)
            .map_err(|e| format!("reading a length failed: {e}"))?;
        message.extend_from_slice(&octets);
        octets
            .iter()
            .fold(0_usize, |length, octet| length << 8 | usize::from(*octet))
    };
    let mut content = vec![0_u8; length];
    wire.read_exact(&mut content)
        .map_err(|e| format!("reading a message failed: {e}"))?;
    message.extend_from_slice(&content);
    Ok(Some(message))
}
