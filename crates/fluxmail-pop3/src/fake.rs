//! A scripted POP3 server on 127.0.0.1 for the tests: it follows the steps a
//! test lists, in order, and reports any deviation.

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
    /// Sends `text` as is.
    Send(String),
    /// The client's next line must be `line`, without its line break. A
    /// client that sends its commands in a batch is only served when the
    /// script expects them all before answering.
    Expect(String),
    /// Tells a thread of the test that the script got this far.
    Notify(Sender<()>),
    /// Does nothing for a while: a server taking its time over an answer.
    Pause(Duration),
    /// Starts TLS on the connection (after answering `STLS`).
    Upgrade,
    /// Reads what the client sends until it hangs up.
    Drain,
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
    port: u16,
    thread: JoinHandle<Result<Vec<String>, String>>,
}

impl FakeServer {
    /// Listens on an ephemeral port and serves one connection with the
    /// script `steps` makes of the port.
    pub(crate) fn start(transport: Transport, steps: impl FnOnce(u16) -> Vec<Step>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let steps = steps(port);
        let thread = std::thread::spawn(move || serve(&listener, &transport, steps));
        Self { port, thread }
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// Waits for the script to end and returns the lines the client sent.
    /// Fails the test if the client deviated from the script or left it
    /// unfinished.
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

#[expect(
    clippy::disallowed_methods,
    reason = "the scripted server is a thread of its own; waiting is the point"
)]
fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

fn serve(
    listener: &TcpListener,
    transport: &Transport,
    steps: Vec<Step>,
) -> Result<Vec<String>, String> {
    let (tcp, _) = listener.accept().map_err(|e| e.to_string())?;
    tcp.set_read_timeout(Some(PATIENCE))
        .map_err(|e| e.to_string())?;
    tcp.set_write_timeout(Some(PATIENCE))
        .map_err(|e| e.to_string())?;
    let wire = match transport {
        Transport::ImplicitTls(config) => Wire::tls(config, tcp)?,
        Transport::Plain | Transport::StartTls(_) => Wire::Plain(tcp),
    };
    let mut reader = BufReader::new(wire);
    let mut received = Vec::new();
    for step in steps {
        match step {
            Step::Send(text) => {
                let wire = reader.get_mut();
                wire.write_all(text.as_bytes())
                    .and_then(|()| wire.flush())
                    .map_err(|e| format!("cannot send {text:?}: {e}"))?;
            }
            Step::Expect(expected) => {
                let mut line = String::new();
                let read = reader
                    .read_line(&mut line)
                    .map_err(|e| format!("waiting for {expected:?}: {e}"))?;
                if read == 0 {
                    return Err(format!("the client hung up; expected {expected:?}"));
                }
                let line = line.trim_end_matches(['\r', '\n']);
                if line != expected {
                    return Err(format!("expected {expected:?}, the client sent {line:?}"));
                }
                received.push(line.to_owned());
            }
            Step::Notify(sender) => sender.send(()).map_err(|e| e.to_string())?,
            Step::Pause(wait) => pause(wait),
            Step::Upgrade => {
                let Transport::StartTls(config) = transport else {
                    return Err("Upgrade needs a StartTls transport".to_owned());
                };
                if !reader.buffer().is_empty() {
                    return Err("the client sent data before the TLS handshake".to_owned());
                }
                let Wire::Plain(tcp) = reader.into_inner() else {
                    return Err("the connection is encrypted already".to_owned());
                };
                reader = BufReader::new(Wire::tls(config, tcp)?);
            }
            Step::Drain => {
                let mut line = String::new();
                // A hang-up or a reset ends the wait alike.
                while reader.read_line(&mut line).is_ok_and(|read| read > 0) {
                    received.push(line.trim_end_matches(['\r', '\n']).to_owned());
                    line.clear();
                }
            }
        }
    }
    Ok(received)
}
