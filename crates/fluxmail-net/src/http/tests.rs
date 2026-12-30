//! HTTP clients against loopback servers: plain, TLS with pins, through a
//! proxy, and with a client certificate.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread::JoinHandle;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};

use super::*;
use crate::{NetworkConfig, Pin, Proxy, ProxyChoice, ProxyKind, hex, sha256};

fn builder() -> ureq::config::ConfigBuilder<AgentScope> {
    Agent::config_builder().http_status_as_error(false)
}

/// Reads one request head from `stream`; returns its request line.
fn request_line(stream: &mut impl Read) -> String {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
    }
    first.trim_end().to_owned()
}

const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi";

fn serve_http() -> (u16, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let (mut tcp, _) = listener.accept().unwrap();
        let line = request_line(&mut tcp);
        tcp.write_all(OK).unwrap();
        line
    });
    (port, handle)
}

fn tls_server(names: &[&str]) -> (u16, Vec<u8>, JoinHandle<Option<String>>) {
    serve_tls(names, None)
}

/// A TLS server for one request; with `client` (DER) it ends the handshake of
/// a client that does not present that certificate.
fn serve_tls(names: &[&str], client: Option<&[u8]>) -> (u16, Vec<u8>, JoinHandle<Option<String>>) {
    let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    let certified = rcgen::generate_simple_self_signed(names).unwrap();
    let der = certified.cert.der().to_vec();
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
    let config = Arc::new(
        builder
            .with_single_cert(
                vec![CertificateDer::from(der.clone())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                    certified.signing_key.serialize_der(),
                )),
            )
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        let mut stream = StreamOwned::new(ServerConnection::new(config).unwrap(), tcp);
        if stream.conn.complete_io(&mut stream.sock).is_err() {
            return None;
        }
        let line = request_line(&mut stream);
        stream.write_all(OK).unwrap();
        stream.flush().unwrap();
        Some(line)
    });
    (port, der, handle)
}

fn pinned(network: &Network, host: &str, port: u16, der: &[u8]) {
    network.configure(NetworkConfig {
        pins: vec![Pin {
            host: host.to_owned(),
            port,
            sha256: sha256(der),
        }],
        ..NetworkConfig::default()
    });
}

#[test]
fn a_plain_request_goes_through_the_network() {
    let (port, served) = serve_http();
    let agent = agent(&Network::new(), None, builder());
    let mut response = agent
        .get(&format!("http://127.0.0.1:{port}/a?b=1"))
        .call()
        .unwrap();
    assert_eq!(response.body_mut().read_to_string().unwrap(), "hi");
    assert_eq!(served.join().unwrap(), "GET /a?b=1 HTTP/1.1");
}

#[test]
fn an_untrusted_server_fails_with_its_fingerprint_until_it_is_pinned() {
    let (port, der, served) = tls_server(&["localhost"]);
    let network = Network::new();
    let agent = agent(&network, None, builder());
    let url = format!("https://localhost:{port}/");

    let error = agent.get(&url).call().unwrap_err();
    let refused = untrusted_certificate(&error).unwrap_or_else(|| panic!("{error:?}"));
    assert_eq!(refused.sha256, hex(&sha256(&der)));
    assert_eq!(served.join().unwrap(), None);

    // The same agent, a fresh listener on the pinned port.
    let (port, der, served) = tls_server(&["localhost"]);
    pinned(&network, "localhost", port, &der);
    let mut response = agent
        .get(&format!("https://localhost:{port}/x"))
        .call()
        .unwrap();
    assert_eq!(response.body_mut().read_to_string().unwrap(), "hi");
    assert_eq!(served.join().unwrap().as_deref(), Some("GET /x HTTP/1.1"));
}

#[test]
fn a_client_certificate_reaches_a_server_that_asks_for_one() {
    let client =
        rcgen::generate_simple_self_signed(vec!["client.example.test".to_owned()]).unwrap();
    let client_der = client.cert.der().to_vec();
    let identity =
        ClientIdentity::from_parts(&client_der, &client.signing_key.serialize_pem()).unwrap();
    let network = Network::new();

    // Without an identity the server ends the handshake; that is not a
    // certificate the person could pin.
    let (port, der, served) = serve_tls(&["localhost"], Some(&client_der));
    pinned(&network, "localhost", port, &der);
    let error = agent(&network, None, builder())
        .get(&format!("https://localhost:{port}/"))
        .call()
        .unwrap_err();
    assert!(untrusted_certificate(&error).is_none(), "{error:?}");
    assert_eq!(served.join().unwrap(), None);

    let (port, der, served) = serve_tls(&["localhost"], Some(&client_der));
    pinned(&network, "localhost", port, &der);
    let mut response = agent(&network, Some(&identity), builder())
        .get(&format!("https://localhost:{port}/mail"))
        .call()
        .unwrap();
    assert_eq!(response.body_mut().read_to_string().unwrap(), "hi");
    assert_eq!(
        served.join().unwrap().as_deref(),
        Some("GET /mail HTTP/1.1")
    );
}

#[test]
fn requests_go_through_the_proxy_with_the_name_unresolved() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = proxy.local_addr().unwrap().port();
    let served = std::thread::spawn(move || {
        let (mut tcp, _) = proxy.accept().unwrap();
        let connect = request_line(&mut tcp);
        tcp.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .unwrap();
        let request = request_line(&mut tcp);
        tcp.write_all(OK).unwrap();
        (connect, request)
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
    let agent = agent(&network, None, builder());
    let mut response = agent.get("http://mail.invalid:8080/p").call().unwrap();
    assert_eq!(response.body_mut().read_to_string().unwrap(), "hi");
    let (connect, request) = served.join().unwrap();
    assert_eq!(connect, "CONNECT mail.invalid:8080 HTTP/1.1");
    assert_eq!(request, "GET /p HTTP/1.1");
}

/// Two accounts share an agent; only one has a proxy.
#[test]
fn a_pooled_connection_serves_only_the_scope_it_was_opened_in() {
    const DIRECT: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\ndirect";

    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = origin.local_addr().unwrap().port();
    // Takes one connection only, so a direct request succeeds only on it.
    std::thread::spawn(move || {
        let (mut tcp, _) = origin.accept().unwrap();
        while !request_line(&mut tcp).is_empty() {
            tcp.write_all(DIRECT).unwrap();
        }
    });
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = proxy.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut tcp, _) = proxy.accept().unwrap();
        request_line(&mut tcp);
        tcp.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .unwrap();
        request_line(&mut tcp);
        tcp.write_all(OK).unwrap();
    });

    let network = Network::new();
    network.configure(NetworkConfig {
        scoped: vec![(
            "proxied".to_owned(),
            ProxyChoice::Proxy(Proxy {
                kind: ProxyKind::HttpConnect,
                host: "127.0.0.1".to_owned(),
                port: proxy_port,
                credentials: None,
            }),
        )],
        ..NetworkConfig::default()
    });
    let agent = agent(
        &network,
        None,
        builder().timeout_global(Some(std::time::Duration::from_secs(10))),
    );
    let fetch = |scope: &str| {
        let _scope = network.enter(scope);
        let mut response = agent
            .get(&format!("http://127.0.0.1:{port}/"))
            .call()
            .unwrap();
        response.body_mut().read_to_string().unwrap()
    };

    assert_eq!(fetch("direct"), "direct");
    // The same scope keeps the connection.
    assert_eq!(fetch("direct"), "direct");
    assert_eq!(fetch("proxied"), "hi");
}

#[test]
fn a_refusing_connection_is_an_error_not_a_hang() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let agent = agent(&Network::new(), None, builder());
    let error = agent
        .get(&format!("http://127.0.0.1:{port}/"))
        .call()
        .unwrap_err();
    assert!(matches!(error, Error::Io(_)), "{error:?}");
    let error = agent.get("ftp://127.0.0.1/").call().unwrap_err();
    assert!(!matches!(error, Error::Io(_)), "{error:?}");
}

#[test]
fn a_restricted_agent_dials_only_destinations_that_pass() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let agent = restricted_agent(&Network::new(), Arc::new(|ip| !ip.is_loopback()), builder());
    let error = agent
        .get(&format!("http://127.0.0.1:{port}/"))
        .call()
        .unwrap_err();
    assert!(
        matches!(&error, ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied),
        "{error:?}"
    );
    assert!(
        matches!(
            connect_error(&error),
            Some(crate::ConnectError::Forbidden { .. })
        ),
        "{error:?}"
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let (port, served) = serve_http();
    let agent = restricted_agent(&Network::new(), Arc::new(|ip| ip.is_loopback()), builder());
    let mut response = agent
        .get(&format!("http://127.0.0.1:{port}/ok"))
        .call()
        .unwrap();
    assert_eq!(response.body_mut().read_to_string().unwrap(), "hi");
    assert_eq!(served.join().unwrap(), "GET /ok HTTP/1.1");
}

#[test]
fn a_proxy_cannot_be_checked_for_names_but_is_for_addresses() {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let network = Network::new();
    network.configure(NetworkConfig {
        proxy: ProxyChoice::Proxy(Proxy {
            kind: ProxyKind::HttpConnect,
            host: "127.0.0.1".to_owned(),
            port: proxy.local_addr().unwrap().port(),
            credentials: None,
        }),
        ..NetworkConfig::default()
    });
    proxy.set_nonblocking(true).unwrap();
    let agent = restricted_agent(&network, Arc::new(|_| false), builder());
    let error = agent.get("http://192.0.2.1/").call().unwrap_err();
    assert!(
        matches!(&error, ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied),
        "{error:?}"
    );
    assert_eq!(
        proxy.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn a_custom_direct_resolver_locks_the_dial_and_keeps_the_host() {
    use std::net::IpAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = std::thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(tcp);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let mut host = None;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("host") {
                host = Some(value.trim().to_owned());
            }
        }
        reader.get_mut().write_all(OK).unwrap();
        (first.trim().to_owned(), host)
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let resolver_calls = Arc::clone(&calls);
    let resolver: Arc<DirectResolver> = Arc::new(
        move |host: &str,
              port: u16,
              _timeout: std::time::Duration|
              -> Result<Vec<SocketAddr>, crate::ConnectError> {
            assert_eq!(host, "unsubscribe.example.test");
            resolver_calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![SocketAddr::new(
                IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                port,
            )])
        },
    );
    let agent = restricted_agent_with_resolver(
        &Network::new(),
        Arc::new(|ip: IpAddr| ip.is_loopback()),
        resolver,
        builder(),
    );
    let mut response = agent
        .get(&format!(
            "http://unsubscribe.example.test:{port}/unsubscribe?token=1"
        ))
        .call()
        .unwrap();
    assert_eq!(response.body_mut().read_to_string().unwrap(), "hi");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (line, host) = served.join().unwrap();
    assert_eq!(line, "GET /unsubscribe?token=1 HTTP/1.1");
    let expected_host = format!("unsubscribe.example.test:{port}");
    assert_eq!(host.as_deref(), Some(expected_host.as_str()));
}

/// Surge and Clash answer lookups with addresses of their own (Fake-IP) and
/// set themselves as the system's proxy on loopback: names go to the proxy
/// unresolved, and only a host the system excepts is resolved and checked.
#[test]
fn a_local_system_proxy_gets_names_and_its_exceptions_are_still_checked() {
    use std::net::IpAddr;
    use std::sync::Mutex;

    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = proxy.local_addr().unwrap().port();
    let served = std::thread::spawn(move || {
        let (mut tcp, _) = proxy.accept().unwrap();
        let connect = request_line(&mut tcp);
        tcp.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .unwrap();
        request_line(&mut tcp);
        tcp.write_all(OK).unwrap();
        connect
    });
    let settings = format!(
        "<dictionary> {{\n  ExceptionsList : <array> {{\n    0 : *.direct.test\n  }}\n  \
         HTTPEnable : 1\n  HTTPPort : {port}\n  HTTPProxy : 127.0.0.1\n}}\n"
    );
    let network = Network::new().with_system(crate::system::System::scripted(
        Arc::new(|_| None),
        Some(settings.leak()),
    ));
    network.configure(NetworkConfig {
        proxy: ProxyChoice::System,
        ..NetworkConfig::default()
    });
    let resolved = Arc::new(Mutex::new(Vec::new()));
    let hosts = Arc::clone(&resolved);
    let resolver: Arc<DirectResolver> = Arc::new(
        move |host: &str,
              _port: u16,
              _timeout: std::time::Duration|
              -> Result<Vec<SocketAddr>, crate::ConnectError> {
            hosts.lock().unwrap().push(host.to_owned());
            Err(crate::ConnectError::Forbidden {
                host: host.to_owned(),
            })
        },
    );
    // Only public addresses are allowed, which the proxy's own is not.
    let agent = restricted_agent_with_resolver(
        &network,
        Arc::new(|ip: IpAddr| !ip.is_loopback()),
        resolver,
        builder(),
    );
    agent.get("http://icons.example.test/p").call().unwrap();
    assert!(resolved.lock().unwrap().is_empty());
    assert_eq!(
        served.join().unwrap(),
        "CONNECT icons.example.test:80 HTTP/1.1"
    );
    assert!(agent.get("http://a.direct.test/p").call().is_err());
    assert_eq!(*resolved.lock().unwrap(), ["a.direct.test"]);
}

#[test]
fn a_custom_direct_resolver_is_not_called_through_a_proxy() {
    use std::net::IpAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = proxy.local_addr().unwrap().port();
    let served = std::thread::spawn(move || {
        let (mut tcp, _) = proxy.accept().unwrap();
        let connect = request_line(&mut tcp);
        tcp.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .unwrap();
        let request = request_line(&mut tcp);
        tcp.write_all(OK).unwrap();
        (connect, request)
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
    let calls = Arc::new(AtomicUsize::new(0));
    let resolver_calls = Arc::clone(&calls);
    let resolver: Arc<DirectResolver> = Arc::new(
        move |host: &str,
              _port: u16,
              _timeout: std::time::Duration|
              -> Result<Vec<SocketAddr>, crate::ConnectError> {
            resolver_calls.fetch_add(1, Ordering::SeqCst);
            Err(crate::ConnectError::Forbidden {
                host: host.to_owned(),
            })
        },
    );
    let agent =
        restricted_agent_with_resolver(&network, Arc::new(|_: IpAddr| true), resolver, builder());
    let mut response = agent.get("http://mail.invalid:8080/p").call().unwrap();
    assert_eq!(response.body_mut().read_to_string().unwrap(), "hi");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let (connect, request) = served.join().unwrap();
    assert_eq!(connect, "CONNECT mail.invalid:8080 HTTP/1.1");
    assert_eq!(request, "GET /p HTTP/1.1");
}
