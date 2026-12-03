//! The network layer against loopback servers: who is trusted, what a
//! refusal says, the proxy, client certificates and channel binding.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread::JoinHandle;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};

use super::*;

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A certificate, its key, and a server configuration presenting it.
struct Identity {
    der: Vec<u8>,
    key_pem: String,
    key_der: Vec<u8>,
}

impl Identity {
    fn self_signed(names: &[&str]) -> Self {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        let certified = rcgen::generate_simple_self_signed(names).unwrap();
        Self {
            der: certified.cert.der().to_vec(),
            key_pem: certified.signing_key.serialize_pem(),
            key_der: certified.signing_key.serialize_der(),
        }
    }

    fn server(&self, versions: &[&'static rustls::SupportedProtocolVersion]) -> ServerConfig {
        self.server_with(versions, vec![self.der.clone()])
    }

    fn server_with(
        &self,
        versions: &[&'static rustls::SupportedProtocolVersion],
        chain: Vec<Vec<u8>>,
    ) -> ServerConfig {
        ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(versions)
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                chain.into_iter().map(CertificateDer::from).collect(),
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone())),
            )
            .unwrap()
    }
}

fn both() -> &'static [&'static rustls::SupportedProtocolVersion] {
    rustls::ALL_VERSIONS
}

/// What one served connection saw.
#[derive(Debug, PartialEq)]
enum Served {
    Request(Vec<u8>),
    Failed,
}

/// Serves `connections` connections; each answers `ping` with `pong!`.
/// `inspect` sees each connection after the exchange.
fn serve(
    config: ServerConfig,
    connections: usize,
    inspect: impl Fn(&ServerConnection) + Send + 'static,
) -> (u16, JoinHandle<Vec<Served>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(config);
    let handle = std::thread::spawn(move || {
        let mut served = Vec::new();
        for _ in 0..connections {
            let (tcp, _) = listener.accept().unwrap();
            let mut stream =
                StreamOwned::new(ServerConnection::new(Arc::clone(&config)).unwrap(), tcp);
            let mut request = [0u8; 4];
            match stream.read_exact(&mut request) {
                Ok(()) => {
                    stream.write_all(b"pong!").unwrap();
                    stream.flush().unwrap();
                    inspect(&stream.conn);
                    served.push(Served::Request(request.to_vec()));
                }
                Err(_) => served.push(Served::Failed),
            }
        }
        served
    });
    (port, handle)
}

/// Sends `ping` over TLS to `name` at `127.0.0.1:port`.
fn ping(
    network: &Network,
    name: &str,
    port: u16,
    identity: Option<&ClientIdentity>,
) -> io::Result<Transport> {
    let tcp = network
        .connect("127.0.0.1", port, Timeouts::default())
        .unwrap();
    let config = network.tls(name, port, identity).unwrap();
    let mut transport = Transport::tls(&config, name, tcp).unwrap();
    transport.write_all(b"ping")?;
    transport.flush()?;
    let mut answer = [0u8; 5];
    transport.read_exact(&mut answer)?;
    if &answer != b"pong!" {
        return Err(io::Error::other("unexpected answer"));
    }
    Ok(transport)
}

fn refusal(error: &io::Error) -> &UntrustedCertificate {
    untrusted(error).unwrap_or_else(|| panic!("not an untrusted-certificate error: {error:?}"))
}

fn pin(host: &str, port: u16, der: &[u8]) -> NetworkConfig {
    NetworkConfig {
        pins: vec![Pin {
            host: host.to_owned(),
            port,
            sha256: sha256(der),
        }],
        ..NetworkConfig::default()
    }
}

#[test]
fn a_self_signed_server_is_refused_with_its_fingerprint_until_it_is_pinned() {
    let server = Identity::self_signed(&["localhost"]);
    let (port, served) = serve(server.server(both()), 2, |_| {});
    let network = Network::new();

    let error = ping(&network, "localhost", port, None).err().unwrap();
    let refused = refusal(&error);
    assert_eq!(refused.sha256, hex(&sha256(&server.der)));
    assert!(refused.to_string().contains(&refused.sha256));

    network.configure(pin("LocalHost.", port, &server.der));
    ping(&network, "localhost", port, None).unwrap();
    assert_eq!(
        served.join().unwrap(),
        [Served::Failed, Served::Request(b"ping".to_vec())]
    );
}

#[test]
fn a_pin_covers_one_host_port_and_one_certificate() {
    let server = Identity::self_signed(&["localhost"]);
    let other = Identity::self_signed(&["localhost"]);
    let (port, served) = serve(server.server(both()), 3, |_| {});
    let network = Network::new();

    network.configure(pin("localhost", port, &other.der));
    let error = ping(&network, "localhost", port, None).err().unwrap();
    assert_eq!(refusal(&error).sha256, hex(&sha256(&server.der)));
    network.configure(pin("localhost", port.wrapping_add(1), &server.der));
    assert!(untrusted(&ping(&network, "localhost", port, None).err().unwrap()).is_some());
    network.configure(pin("localhost", port, &server.der));
    ping(&network, "localhost", port, None).unwrap();
    served.join().unwrap();
}

#[test]
fn a_pin_accepts_the_exact_leaf_whatever_its_name() {
    let server = Identity::self_signed(&["somewhere.else.test"]);
    let (port, served) = serve(server.server(both()), 1, |_| {});
    let network = Network::new();
    network.configure(pin("mail.example.test", port, &server.der));
    ping(&network, "mail.example.test", port, None).unwrap();
    served.join().unwrap();
}

/// A CA and a leaf for `names` it issued: (CA DER, leaf identity, chain).
fn issued_by_ca(names: &[&str]) -> (Vec<u8>, Identity) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, &ca_key);

    let leaf_key = KeyPair::generate().unwrap();
    let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    let leaf = CertificateParams::new(names)
        .unwrap()
        .signed_by(&leaf_key, &issuer)
        .unwrap();
    (
        ca.der().to_vec(),
        Identity {
            der: leaf.der().to_vec(),
            key_pem: leaf_key.serialize_pem(),
            key_der: leaf_key.serialize_der(),
        },
    )
}

#[test]
fn an_added_authority_vouches_for_the_names_it_signed() {
    let (ca, server) = issued_by_ca(&["localhost"]);
    let (port, served) = serve(server.server(both()), 3, |_| {});
    let network = Network::new();
    let error = ping(&network, "localhost", port, None).err().unwrap();
    assert!(
        refusal(&error).reason.contains("UnknownIssuer"),
        "{error:?}"
    );

    network.configure(NetworkConfig {
        authorities: vec![ca],
        ..NetworkConfig::default()
    });
    ping(&network, "localhost", port, None).unwrap();
    // The authority did not sign this name.
    let error = ping(&network, "mail.example.test", port, None)
        .err()
        .unwrap();
    assert_eq!(refusal(&error).sha256, hex(&sha256(&server.der)));
    served.join().unwrap();
}

#[test]
fn the_inspector_reads_the_chain_an_untrusted_server_presents() {
    let (ca, server) = issued_by_ca(&["localhost"]);
    let chain = vec![server.der.clone(), ca.clone()];
    let (port, served) = serve(server.server_with(both(), chain.clone()), 1, |_| {});
    let network = Network::new();
    let tcp = network
        .connect("localhost", port, Timeouts::default())
        .unwrap();
    let config = network.inspector().unwrap();
    let mut transport = Transport::tls(&config, "localhost", tcp).unwrap();
    transport.handshake().unwrap();
    assert_eq!(transport.peer_certificates().unwrap(), chain);
    transport.close();
    assert_eq!(served.join().unwrap(), [Served::Failed]);
}

#[test]
fn a_client_certificate_is_offered_to_a_server_that_asks() {
    let client = Identity::self_signed(&["client.example.test"]);
    let server = Identity::self_signed(&["localhost"]);
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(client.der.clone())).unwrap();
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider())
        .build()
        .unwrap();
    let config = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![CertificateDer::from(server.der.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server.key_der.clone())),
        )
        .unwrap();
    let presented = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&presented);
    let (port, served) = serve(config, 2, move |connection| {
        let chain = connection
            .peer_certificates()
            .map(|chain| chain.iter().map(|der| der.to_vec()).collect::<Vec<_>>());
        seen.lock().unwrap().push(chain);
    });
    let network = Network::new();
    network.configure(pin("localhost", port, &server.der));

    // Without an identity the server ends the handshake.
    assert!(ping(&network, "localhost", port, None).is_err());
    let identity = ClientIdentity::from_parts(&client.der, &client.key_pem).unwrap();
    ping(&network, "localhost", port, Some(&identity)).unwrap();
    assert_eq!(
        served.join().unwrap(),
        [Served::Failed, Served::Request(b"ping".to_vec())]
    );
    assert_eq!(
        presented.lock().unwrap().as_slice(),
        [Some(vec![client.der])]
    );
}

#[test]
fn an_unusable_client_identity_is_refused() {
    let client = Identity::self_signed(&["client.example.test"]);
    assert!(matches!(
        ClientIdentity::from_parts(&client.der, "not a key"),
        Err(ConnectError::Identity(_))
    ));
    assert!(matches!(
        ClientIdentity::from_parts(&[], &client.key_pem),
        Err(ConnectError::Identity(_))
    ));
    let shown = format!(
        "{:?}",
        ClientIdentity::from_parts(&client.der, &client.key_pem).unwrap()
    );
    assert!(
        !shown.contains(
            client
                .key_pem
                .trim_start_matches("-----BEGIN PRIVATE KEY-----")
        )
    );
}

#[test]
fn channel_binding_matches_what_the_server_derives() {
    let server = Identity::self_signed(&["localhost"]);
    let network = Network::new();
    network.configure(pin("localhost", 0, &server.der));

    // TLS 1.3: the exporter, which both ends compute from the session.
    let exported = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&exported);
    let (port, served) = serve(
        server.server(&[&rustls::version::TLS13]),
        1,
        move |connection| {
            let mut out = [0u8; 32];
            connection
                .export_keying_material(&mut out, b"EXPORTER-Channel-Binding", Some(&[]))
                .unwrap();
            sink.lock().unwrap().extend_from_slice(&out);
        },
    );
    network.configure(pin("localhost", port, &server.der));
    let transport = ping(&network, "localhost", port, None).unwrap();
    let binding = transport.channel_binding().unwrap();
    assert_eq!(binding.kind, "tls-exporter");
    assert_eq!(binding.data, *exported.lock().unwrap());
    served.join().unwrap();

    // TLS 1.2: the hash of the server's certificate.
    let (port, served) = serve(server.server(&[&rustls::version::TLS12]), 1, |_| {});
    network.configure(pin("localhost", port, &server.der));
    let transport = ping(&network, "localhost", port, None).unwrap();
    let binding = transport.channel_binding().unwrap();
    assert_eq!(binding.kind, "tls-server-end-point");
    assert_eq!(binding.data, sha256(&server.der));
    served.join().unwrap();
}

#[test]
fn channel_binding_needs_a_finished_tls_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let network = Network::new();
    let tcp = network
        .connect("127.0.0.1", port, Timeouts::default())
        .unwrap();
    let plain = Transport::plain(tcp);
    assert!(plain.channel_binding().is_none());
    let tcp = network
        .connect("127.0.0.1", port, Timeouts::default())
        .unwrap();
    let config = network.tls("localhost", port, None).unwrap();
    let before = Transport::tls(&config, "localhost", tcp).unwrap();
    assert!(before.is_encrypted());
    assert!(before.channel_binding().is_none());
    assert!(before.peer_certificates().is_none());
}

#[test]
fn a_proxy_carries_every_connection_and_resolves_the_name_itself() {
    let proxy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = proxy_listener.local_addr().unwrap().port();
    let proxy = std::thread::spawn(move || {
        let (mut tcp, _) = proxy_listener.accept().unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            tcp.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        tcp.write_all(b"HTTP/1.1 200 Connection established\r\n\r\nhello")
            .unwrap();
        String::from_utf8(head).unwrap()
    });
    let network = Network::new();
    network.configure(NetworkConfig {
        proxy: Some(Proxy {
            kind: ProxyKind::HttpConnect,
            host: "127.0.0.1".to_owned(),
            port: proxy_port,
            credentials: None,
        }),
        ..NetworkConfig::default()
    });
    let mut tcp = network
        .connect("imap.example.test", 993, Timeouts::default())
        .unwrap();
    let mut greeting = [0u8; 5];
    tcp.read_exact(&mut greeting).unwrap();
    assert_eq!(&greeting, b"hello");
    let head = proxy.join().unwrap();
    assert!(
        head.starts_with("CONNECT imap.example.test:993 HTTP/1.1\r\n"),
        "{head}"
    );
}

#[test]
fn an_unreachable_proxy_is_named_in_the_error() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let network = Network::new();
    network.configure(NetworkConfig {
        proxy: Some(Proxy {
            kind: ProxyKind::Socks5,
            host: "127.0.0.1".to_owned(),
            port,
            credentials: None,
        }),
        ..NetworkConfig::default()
    });
    let error = network
        .connect("imap.example.test", 993, Timeouts::default())
        .unwrap_err();
    assert!(
        matches!(&error, ConnectError::Proxy { proxy, .. } if proxy == &format!("127.0.0.1:{port}")),
        "{error:?}"
    );
}
