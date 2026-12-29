//! The network layer against loopback servers: who is trusted, what a
//! refusal says, the proxy, client certificates and channel binding.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::thread::JoinHandle;

use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, CrlDistributionPoint,
    IsCa, Issuer, KeyPair, KeyUsagePurpose, RevocationReason, RevokedCertParams, SerialNumber,
    date_time_ymd,
};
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
    let config = Arc::new(config);
    serve_in_turn(vec![config; connections], inspect)
}

/// Serves one connection with each configuration, in order, on one port.
fn serve_in_turn(
    configs: Vec<Arc<ServerConfig>>,
    inspect: impl Fn(&ServerConnection) + Send + 'static,
) -> (u16, JoinHandle<Vec<Served>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let mut served = Vec::new();
        for config in configs {
            let (tcp, _) = listener.accept().unwrap();
            let mut stream = StreamOwned::new(ServerConnection::new(config).unwrap(), tcp);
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
fn a_server_with_no_tls_version_or_cipher_suite_in_common_is_named_as_such() {
    let network = Network::new();
    // The fatal alerts `handshake_failure` and `protocol_version`, then an
    // alert about something else, and a hang-up.
    let answers: [&[u8]; 4] = [
        &[21, 3, 3, 0, 2, 2, 40],
        &[21, 3, 3, 0, 2, 2, 70],
        &[21, 3, 3, 0, 2, 2, 80],
        &[],
    ];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        for answer in answers {
            let (mut stream, _) = listener.accept().unwrap();
            // The `ClientHello`'s record, so that closing resets nothing.
            let mut header = [0u8; 5];
            stream.read_exact(&mut header).unwrap();
            let length = u16::from_be_bytes([header[3], header[4]]);
            let mut hello = vec![0u8; usize::from(length)];
            stream.read_exact(&mut hello).unwrap();
            stream.write_all(answer).unwrap();
        }
    });
    for named in [true, true, false, false] {
        let error = ping(&network, "localhost", port, None).err().unwrap();
        assert_eq!(incompatible(&error).is_some(), named, "{error:?}");
    }
    server.join().unwrap();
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
        proxy: ProxyChoice::Proxy(Proxy {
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
        proxy: ProxyChoice::Proxy(Proxy {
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

fn proxy_at(kind: ProxyKind, host: &str, port: u16) -> Proxy {
    Proxy {
        kind,
        host: host.to_owned(),
        port,
        credentials: None,
    }
}

fn pin_of(host: &str, port: u16, digest: [u8; 32]) -> Pin {
    Pin {
        host: host.to_owned(),
        port,
        sha256: digest,
    }
}

/// Reads one byte at a time until `end` closes the text.
fn read_until(stream: &mut impl Read, end: &[u8]) -> Vec<u8> {
    let mut text = Vec::new();
    let mut byte = [0u8; 1];
    while !text.ends_with(end) {
        stream.read_exact(&mut byte).unwrap();
        text.push(byte[0]);
    }
    text
}

#[test]
fn socks4a_through_the_network_sends_the_name_and_leaves_the_servers_bytes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let proxy = std::thread::spawn(move || {
        let (mut tcp, _) = listener.accept().unwrap();
        let mut head = [0u8; 8];
        tcp.read_exact(&mut head).unwrap();
        let user = read_until(&mut tcp, b"\0");
        let host = read_until(&mut tcp, b"\0");
        tcp.write_all(&[0, 90, 0, 0, 0, 0, 0, 0]).unwrap();
        tcp.write_all(b"hello").unwrap();
        (head, user, host)
    });
    let network = Network::new();
    network.configure(NetworkConfig {
        proxy: ProxyChoice::Proxy(Proxy {
            credentials: Some(ProxyCredentials {
                username: "bob".to_owned(),
                password: "ignored".to_owned(),
            }),
            ..proxy_at(ProxyKind::Socks4, "127.0.0.1", proxy_port)
        }),
        ..NetworkConfig::default()
    });
    let mut tcp = network
        .connect("imap.example.test", 993, Timeouts::default())
        .unwrap();
    let mut greeting = [0u8; 5];
    tcp.read_exact(&mut greeting).unwrap();
    assert_eq!(&greeting, b"hello");
    let (head, user, host) = proxy.join().unwrap();
    // Version 4, CONNECT, the port, and 0.0.0.1: "the name follows".
    assert_eq!(head[..2], [4, 1]);
    assert_eq!(head[2..4], 993u16.to_be_bytes());
    assert_eq!(head[4..], [0, 0, 0, 1]);
    assert_eq!(user, b"bob\0");
    assert_eq!(host, b"imap.example.test\0");
}

#[test]
fn an_https_proxy_is_reached_over_pinned_tls_and_then_asked_for_the_tunnel() {
    let identity = Identity::self_signed(&["proxy.example.test"]);
    let config = Arc::new(identity.server(both()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let proxy = std::thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        let mut stream = StreamOwned::new(ServerConnection::new(config).unwrap(), tcp);
        let head = read_until(&mut stream, b"\r\n\r\n");
        stream
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\nhello")
            .unwrap();
        stream.flush().unwrap();
        let mut request = [0u8; 4];
        stream.read_exact(&mut request).unwrap();
        stream.write_all(b"pong!").unwrap();
        stream.flush().unwrap();
        (String::from_utf8(head).unwrap(), request)
    });
    let network = Network::new();
    network.configure(NetworkConfig {
        proxy: ProxyChoice::Proxy(proxy_at(ProxyKind::Https, "127.0.0.1", proxy_port)),
        pins: vec![pin_of("127.0.0.1", proxy_port, sha256(&identity.der))],
        ..NetworkConfig::default()
    });
    let mut tcp = network
        .connect("imap.example.test", 993, Timeouts::default())
        .unwrap();
    let mut greeting = [0u8; 5];
    tcp.read_exact(&mut greeting).unwrap();
    assert_eq!(&greeting, b"hello");
    tcp.write_all(b"ping").unwrap();
    let mut answer = [0u8; 5];
    tcp.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"pong!");
    let (head, request) = proxy.join().unwrap();
    assert!(
        head.starts_with("CONNECT imap.example.test:993 HTTP/1.1\r\n"),
        "{head}"
    );
    assert_eq!(&request, b"ping");
}

#[test]
fn an_https_proxy_with_an_untrusted_certificate_is_refused() {
    let identity = Identity::self_signed(&["proxy.example.test"]);
    let (proxy_port, served) = serve(identity.server(both()), 1, |_| {});
    let network = Network::new();
    network.configure(NetworkConfig {
        proxy: ProxyChoice::Proxy(proxy_at(ProxyKind::Https, "127.0.0.1", proxy_port)),
        ..NetworkConfig::default()
    });
    let error = network
        .connect("imap.example.test", 993, Timeouts::default())
        .unwrap_err();
    let ConnectError::Proxy { proxy, reason } = &error else {
        panic!("not a proxy error: {error:?}");
    };
    assert_eq!(proxy, &format!("127.0.0.1:{proxy_port}"));
    assert!(reason.contains(&hex(&sha256(&identity.der))), "{reason}");
    assert_eq!(served.join().unwrap(), [Served::Failed]);
}

#[test]
fn bypass_rules_keep_matching_hosts_off_the_proxy() {
    let network = Network::new();
    network.configure(NetworkConfig {
        proxy: ProxyChoice::Proxy(proxy_at(ProxyKind::Socks5, "proxy.test", 1080)),
        bypass: ["mail.example.test", ".corp.test", "10.0.0.0/8", "fd00::/8"]
            .iter()
            .map(|rule| Bypass::parse(rule).unwrap())
            .collect(),
        ..NetworkConfig::default()
    });
    let proxied = |host: &str| network.route(host).unwrap().is_some();
    assert!(!proxied("mail.example.test"));
    assert!(!proxied("Mail.Example.Test."));
    assert!(proxied("imap.example.test"));
    assert!(!proxied("imap.corp.test"));
    assert!(proxied("imap.corp.test.example"));
    assert!(!proxied("10.20.30.40"));
    assert!(proxied("11.0.0.1"));
    assert!(!proxied("fd00::7"));
    assert!(proxied("fe80::7"));
}

#[test]
fn a_bypassed_destination_is_dialed_directly_even_when_the_proxy_is_down() {
    let dead = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let network = Network::new();
    network.configure(NetworkConfig {
        proxy: ProxyChoice::Proxy(proxy_at(ProxyKind::Socks5, "127.0.0.1", dead)),
        bypass: vec![Bypass::parse("127.0.0.0/8").unwrap()],
        ..NetworkConfig::default()
    });
    network
        .connect("127.0.0.1", port, Timeouts::default())
        .unwrap();
    server.accept().unwrap();
    let error = network
        .connect("imap.example.test", 993, Timeouts::default())
        .unwrap_err();
    assert!(matches!(error, ConnectError::Proxy { .. }), "{error:?}");
}

#[test]
fn an_account_scope_has_its_own_proxy_and_others_follow_the_global_one() {
    let global = proxy_at(ProxyKind::Socks5, "global.test", 1080);
    let mine = proxy_at(ProxyKind::HttpConnect, "mine.test", 3128);
    let network = Network::new();
    network.configure(NetworkConfig {
        proxy: ProxyChoice::Proxy(global.clone()),
        scoped: vec![
            ("work".to_owned(), ProxyChoice::Proxy(mine.clone())),
            ("lab".to_owned(), ProxyChoice::Direct),
        ],
        ..NetworkConfig::default()
    });
    assert_eq!(network.route("a.test").unwrap(), Some(global.clone()));
    {
        let _scope = network.enter("work");
        assert_eq!(network.route("a.test").unwrap(), Some(mine));
    }
    {
        let _scope = network.enter("lab");
        assert_eq!(network.route("a.test").unwrap(), None);
    }
    {
        let _scope = network.enter("unlisted");
        assert_eq!(network.route("a.test").unwrap(), Some(global.clone()));
    }
    assert_eq!(network.route("a.test").unwrap(), Some(global));
}

#[test]
fn the_system_choice_follows_the_environment_and_its_exceptions() {
    let variables = Arc::new(std::sync::Mutex::new(HashMap::<String, String>::new()));
    let reader = Arc::clone(&variables);
    let network = Network::new().with_system(crate::system::System::scripted(
        Arc::new(move |name| reader.lock().unwrap().get(name).cloned()),
        None,
    ));
    network.configure(NetworkConfig {
        proxy: ProxyChoice::System,
        ..NetworkConfig::default()
    });
    assert_eq!(network.route("a.test").unwrap(), None);

    {
        let mut set = variables.lock().unwrap();
        set.insert(
            "HTTPS_PROXY".to_owned(),
            "socks4a://127.0.0.1:1081".to_owned(),
        );
        set.insert("NO_PROXY".to_owned(), ".corp.test,localhost".to_owned());
    }
    assert_eq!(
        network.route("a.test").unwrap(),
        Some(proxy_at(ProxyKind::Socks4, "127.0.0.1", 1081))
    );
    assert_eq!(network.route("imap.corp.test").unwrap(), None);
    assert_eq!(network.route("localhost").unwrap(), None);

    // A variable that names an unusable proxy fails instead of going direct.
    variables
        .lock()
        .unwrap()
        .insert("ALL_PROXY".to_owned(), "ftp://127.0.0.1".to_owned());
    assert!(matches!(
        network.route("a.test"),
        Err(ConnectError::Proxy { .. })
    ));
}

#[test]
fn a_host_keeps_several_pins_and_each_one_is_dropped_on_its_own() {
    let old = Identity::self_signed(&["localhost"]);
    let new = Identity::self_signed(&["localhost"]);
    let (port, served) = serve_in_turn(
        vec![
            Arc::new(old.server(both())),
            Arc::new(new.server(both())),
            Arc::new(old.server(both())),
        ],
        |_| {},
    );
    let network = Network::new();
    network.configure(NetworkConfig {
        pins: vec![
            pin_of("localhost", port, sha256(&old.der)),
            pin_of("localhost", port, sha256(&new.der)),
        ],
        ..NetworkConfig::default()
    });
    // Rotation: the server moves to the new certificate and both work.
    ping(&network, "localhost", port, None).unwrap();
    ping(&network, "localhost", port, None).unwrap();
    // The old pin goes; the new one stays.
    network.configure(pin("localhost", port, &new.der));
    let error = ping(&network, "localhost", port, None).err().unwrap();
    assert_eq!(refusal(&error).sha256, hex(&sha256(&old.der)));
    assert_eq!(
        served.join().unwrap(),
        [
            Served::Request(b"ping".to_vec()),
            Served::Request(b"ping".to_vec()),
            Served::Failed
        ]
    );
}

#[test]
fn a_key_pin_survives_a_renewed_certificate_and_refuses_another_key() {
    let key = KeyPair::generate().unwrap();
    let first = self_signed_with(&key, 1);
    let renewed = self_signed_with(&key, 2);
    let stranger = Identity::self_signed(&["localhost"]);
    assert_ne!(first.der, renewed.der);
    let digest = spki_sha256(&first.der).unwrap();
    assert_eq!(describe(&first.der).unwrap().spki_sha256, hex(&digest));
    assert_eq!(spki_sha256(&renewed.der), Some(digest));
    assert_ne!(spki_sha256(&stranger.der), Some(digest));

    let (port, served) = serve_in_turn(
        vec![
            Arc::new(first.server(both())),
            Arc::new(renewed.server(both())),
            Arc::new(stranger.server(both())),
        ],
        |_| {},
    );
    let network = Network::new();
    network.configure(NetworkConfig {
        key_pins: vec![pin_of("localhost", port, digest)],
        ..NetworkConfig::default()
    });
    ping(&network, "localhost", port, None).unwrap();
    ping(&network, "localhost", port, None).unwrap();
    let error = ping(&network, "localhost", port, None).err().unwrap();
    assert_eq!(refusal(&error).sha256, hex(&sha256(&stranger.der)));
    assert_eq!(
        served.join().unwrap(),
        [
            Served::Request(b"ping".to_vec()),
            Served::Request(b"ping".to_vec()),
            Served::Failed
        ]
    );
}

/// A key's self-signed certificate for `localhost`; the serial tells two
/// certificates of one key apart.
fn self_signed_with(key: &KeyPair, serial: u64) -> Identity {
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    params.serial_number = Some(SerialNumber::from(serial));
    let certificate = params.self_signed(key).unwrap();
    Identity {
        der: certificate.der().to_vec(),
        key_pem: key.serialize_pem(),
        key_der: key.serialize_der(),
    }
}

#[test]
fn connections_to_an_endpoint_share_one_tls_configuration_and_resume_sessions() {
    let server = Identity::self_signed(&["localhost"]);
    let kinds = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&kinds);
    let (port, served) = serve(server.server(both()), 2, move |connection| {
        sink.lock().unwrap().push(connection.handshake_kind());
    });
    let network = Network::new();
    network.configure(pin("localhost", port, &server.der));

    let first = network.tls("LocalHost.", port, None).unwrap();
    let second = network.tls("localhost", port, None).unwrap();
    assert!(Arc::ptr_eq(&first.0, &second.0));
    ping(&network, "localhost", port, None).unwrap();
    ping(&network, "localhost", port, None).unwrap();
    served.join().unwrap();
    assert_eq!(
        *kinds.lock().unwrap(),
        [
            Some(rustls::HandshakeKind::Full),
            Some(rustls::HandshakeKind::Resumed)
        ]
    );

    // Another endpoint, the connections that fetch revocation lists, and a
    // new configuration each get their own.
    let elsewhere = network
        .tls("localhost", port.wrapping_add(1), None)
        .unwrap();
    assert!(!Arc::ptr_eq(&first.0, &elsewhere.0));
    let unchecked = network
        .without_revocation()
        .tls("localhost", port, None)
        .unwrap();
    assert!(!Arc::ptr_eq(&first.0, &unchecked.0));
    network.configure(pin("localhost", port, &server.der));
    let renewed = network.tls("localhost", port, None).unwrap();
    assert!(!Arc::ptr_eq(&first.0, &renewed.0));
}

/// A CA, a leaf for `localhost` that names `list_url` as its revocation
/// list, and the CA's list, which revokes the leaf when `revoked`.
struct Listed {
    ca: Vec<u8>,
    leaf: Identity,
    list: Vec<u8>,
}

fn listed(list_url: &str, revoked: bool) -> Listed {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, &ca_key);

    let leaf_key = KeyPair::generate().unwrap();
    let mut leaf_params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf_params.serial_number = Some(SerialNumber::from(4242u64));
    leaf_params.crl_distribution_points = vec![CrlDistributionPoint {
        uris: vec![list_url.to_owned()],
    }];
    let leaf = leaf_params.signed_by(&leaf_key, &issuer).unwrap();

    let list = CertificateRevocationListParams {
        this_update: date_time_ymd(2020, 1, 1),
        next_update: date_time_ymd(4000, 1, 1),
        crl_number: SerialNumber::from(1u64),
        issuing_distribution_point: None,
        revoked_certs: if revoked {
            vec![RevokedCertParams {
                serial_number: SerialNumber::from(4242u64),
                revocation_time: date_time_ymd(2024, 1, 1),
                reason_code: Some(RevocationReason::KeyCompromise),
                invalidity_date: None,
            }]
        } else {
            Vec::new()
        },
        key_identifier_method: rcgen::KeyIdMethod::Sha256,
    }
    .signed_by(&issuer)
    .unwrap();
    Listed {
        ca: ca.der().to_vec(),
        leaf: Identity {
            der: leaf.der().to_vec(),
            key_pem: leaf_key.serialize_pem(),
            key_der: leaf_key.serialize_der(),
        },
        list: list.der().to_vec(),
    }
}

/// Answers every HTTP request on `listener` with `body`; counts them.
fn serve_list(listener: TcpListener, body: Vec<u8>) -> Arc<AtomicUsize> {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        for tcp in listener.incoming() {
            let Ok(mut tcp) = tcp else { return };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if tcp.read_exact(&mut byte).is_err() {
                    break;
                }
                head.push(byte[0]);
            }
            counter.fetch_add(1, Ordering::SeqCst);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/pkix-crl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            drop(tcp.write_all(header.as_bytes()));
            drop(tcp.write_all(&body));
        }
    });
    hits
}

/// Trusts `ca` and nothing else added.
fn trusting(ca: &[u8]) -> Network {
    let network = Network::new();
    network.configure(NetworkConfig {
        authorities: vec![ca.to_vec()],
        ..NetworkConfig::default()
    });
    network
}

#[test]
fn a_leaf_revoked_by_its_issuers_list_is_refused_unless_pinned() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let list_port = listener.local_addr().unwrap().port();
    let fixture = listed(&format!("http://127.0.0.1:{list_port}/ca.crl"), true);
    let hits = serve_list(listener, fixture.list.clone());
    let (port, served) = serve(fixture.leaf.server(both()), 2, |_| {});
    let network = trusting(&fixture.ca);

    let error = ping(&network, "localhost", port, None).err().unwrap();
    let refused = refusal(&error);
    assert!(refused.revoked, "{refused}");
    assert_eq!(refused.sha256, hex(&sha256(&fixture.leaf.der)));
    assert!(refused.to_string().contains("revoked"), "{refused}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Pinning the certificate is the person's own decision.
    network.configure(NetworkConfig {
        authorities: vec![fixture.ca.clone()],
        ..pin("localhost", port, &fixture.leaf.der)
    });
    ping(&network, "localhost", port, None).unwrap();
    assert_eq!(
        served.join().unwrap(),
        [Served::Failed, Served::Request(b"ping".to_vec())]
    );
}

#[test]
fn only_certificates_a_trust_anchor_vouches_for_name_lists_to_fetch() {
    let count_hits = || {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/ca.crl", listener.local_addr().unwrap());
        (url, serve_list(listener, Vec::new()))
    };
    let (vouched_list, vouched_hits) = count_hits();
    let (stray_list, stray_hits) = count_hits();
    let authority = |name: &str, list: Option<&str>| {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        params.crl_distribution_points = list
            .map(|list| CrlDistributionPoint {
                uris: vec![list.to_owned()],
            })
            .into_iter()
            .collect();
        (params, KeyPair::generate().unwrap())
    };

    let (root_params, root_key) = authority("root", None);
    let root = root_params.self_signed(&root_key).unwrap();
    let root_issuer = Issuer::new(root_params, &root_key);
    let (middle_params, middle_key) = authority("middle", Some(&vouched_list));
    let middle = middle_params.signed_by(&middle_key, &root_issuer).unwrap();
    let middle_issuer = Issuer::new(middle_params, &middle_key);
    let leaf_key = KeyPair::generate().unwrap();
    let mut leaf_params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf_params.is_ca = IsCa::ExplicitNoCa;
    let leaf = leaf_params.signed_by(&leaf_key, &middle_issuer).unwrap();
    // A certificate the leaf's key signed: its holder is no authority.
    let leaf_issuer = Issuer::new(leaf_params, &leaf_key);
    let (by_leaf_params, by_leaf_key) = authority("by the leaf", Some(&stray_list));
    let by_leaf = by_leaf_params
        .signed_by(&by_leaf_key, &leaf_issuer)
        .unwrap();
    // Nor is an authority whose key may not sign certificates.
    let (mut lists_params, lists_key) = authority("lists only", None);
    lists_params.key_usages = vec![KeyUsagePurpose::CrlSign];
    let lists_only = lists_params.signed_by(&lists_key, &root_issuer).unwrap();
    let lists_issuer = Issuer::new(lists_params, &lists_key);
    let (by_lists_params, by_lists_key) = authority("by the list signer", Some(&stray_list));
    let by_lists = by_lists_params
        .signed_by(&by_lists_key, &lists_issuer)
        .unwrap();
    // Sent along, on no chain: the one signs itself, the other claims the
    // root's name with a key the root does not have.
    let (stray_params, stray_key) = authority("stray", Some(&stray_list));
    let stray = stray_params.self_signed(&stray_key).unwrap();
    let (forger_params, forger_key) = authority("root", None);
    let forger = Issuer::new(forger_params, &forger_key);
    let (forged_params, forged_key) = authority("forged", Some(&stray_list));
    let forged = forged_params.signed_by(&forged_key, &forger).unwrap();

    let identity = Identity {
        der: leaf.der().to_vec(),
        key_pem: leaf_key.serialize_pem(),
        key_der: leaf_key.serialize_der(),
    };
    // The server sends its own certificate once more, ahead of what it
    // signed, to have it count as an issuer.
    let chain = [
        leaf.der(),
        leaf.der(),
        by_leaf.der(),
        lists_only.der(),
        by_lists.der(),
        stray.der(),
        forged.der(),
        middle.der(),
    ]
    .map(|der| der.to_vec())
    .to_vec();
    let (port, served) = serve(identity.server_with(both(), chain), 1, |_| {});

    ping(&trusting(root.der()), "localhost", port, None).unwrap();

    served.join().unwrap();
    assert_eq!(vouched_hits.load(Ordering::SeqCst), 1);
    assert_eq!(stray_hits.load(Ordering::SeqCst), 0);
}

#[test]
fn a_list_that_does_not_name_the_leaf_is_fetched_once_and_kept() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let list_port = listener.local_addr().unwrap().port();
    let fixture = listed(&format!("http://127.0.0.1:{list_port}/ca.crl"), false);
    let hits = serve_list(listener, fixture.list.clone());
    let (port, served) = serve(fixture.leaf.server(both()), 2, |_| {});
    let network = trusting(&fixture.ca);
    ping(&network, "localhost", port, None).unwrap();
    ping(&network, "localhost", port, None).unwrap();
    served.join().unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn an_unreachable_or_unreadable_list_does_not_block_the_connection() {
    // Nothing listens at the list's address.
    let gone = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let fixture = listed(&format!("http://127.0.0.1:{gone}/ca.crl"), true);
    let (port, served) = serve(fixture.leaf.server(both()), 1, |_| {});
    ping(&trusting(&fixture.ca), "localhost", port, None).unwrap();
    served.join().unwrap();

    // The server answers with something that is no list; it is not asked
    // again for a while.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let list_port = listener.local_addr().unwrap().port();
    let fixture = listed(&format!("http://127.0.0.1:{list_port}/ca.crl"), true);
    let hits = serve_list(listener, b"not a revocation list".to_vec());
    let (port, served) = serve(fixture.leaf.server(both()), 2, |_| {});
    let network = trusting(&fixture.ca);
    ping(&network, "localhost", port, None).unwrap();
    ping(&network, "localhost", port, None).unwrap();
    served.join().unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn revocation_checking_can_be_switched_off() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let list_port = listener.local_addr().unwrap().port();
    let fixture = listed(&format!("http://127.0.0.1:{list_port}/ca.crl"), true);
    let hits = serve_list(listener, fixture.list.clone());
    let (port, served) = serve(fixture.leaf.server(both()), 1, |_| {});
    let network = Network::new();
    network.configure(NetworkConfig {
        authorities: vec![fixture.ca.clone()],
        revocation: RevocationPolicy::Off,
        ..NetworkConfig::default()
    });
    ping(&network, "localhost", port, None).unwrap();
    served.join().unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[test]
fn only_plain_http_lists_are_fetched_so_no_fetch_needs_a_revocation_check() {
    let lists = TcpListener::bind("127.0.0.1:0").unwrap();
    lists.set_nonblocking(true).unwrap();
    let list_port = lists.local_addr().unwrap().port();
    let fixture = listed(&format!("https://127.0.0.1:{list_port}/ca.crl"), true);
    let (port, served) = serve(fixture.leaf.server(both()), 1, |_| {});
    ping(&trusting(&fixture.ca), "localhost", port, None).unwrap();
    served.join().unwrap();
    assert_eq!(
        lists.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn a_stapled_ocsp_response_that_says_revoked_refuses_the_server() {
    use crate::ocsp::tests::{Reply, pki, revoked, staple};

    let pki = pki();
    // The windows are wide so that the test does not depend on the clock.
    let reply = |forged_by| Reply {
        status: revoked(1_700_000_000),
        this_update: 1_700_000_000,
        next_update: Some(4_000_000_000),
        signer: &pki.ca,
        delegated: false,
        forged_by,
    };
    let good = Reply {
        status: x509_ocsp::CertStatus::good(),
        ..reply(None)
    };
    let with_staple = |ocsp: Vec<u8>| {
        Arc::new(
            ServerConfig::builder_with_provider(provider())
                .with_protocol_versions(both())
                .unwrap()
                .with_no_client_auth()
                .with_single_cert_with_ocsp(
                    vec![CertificateDer::from(pki.leaf.der.clone())],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pki.leaf.key_der.clone())),
                    ocsp,
                )
                .unwrap(),
        )
    };
    let (port, served) = serve_in_turn(
        vec![
            with_staple(staple(&pki.leaf, &pki.ca, &reply(None))),
            with_staple(staple(&pki.leaf, &pki.ca, &good)),
            // Revoked, but not by the issuer: it says nothing.
            with_staple(staple(&pki.leaf, &pki.ca, &reply(Some(&pki.leaf)))),
        ],
        |_| {},
    );
    let network = trusting(&pki.ca.der);

    let error = ping(&network, "localhost", port, None).err().unwrap();
    let refused = refusal(&error);
    assert!(refused.revoked, "{refused}");
    assert!(refused.reason.contains("OCSP"), "{refused}");
    ping(&network, "localhost", port, None).unwrap();
    ping(&network, "localhost", port, None).unwrap();
    assert_eq!(
        served.join().unwrap(),
        [
            Served::Failed,
            Served::Request(b"ping".to_vec()),
            Served::Request(b"ping".to_vec())
        ]
    );
}
