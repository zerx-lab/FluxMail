//! The engine's view of the shared network layer: it hands the settings it
//! keeps to [`fluxmail_net::Network`] (which every connector reads when it
//! connects) and asks it what a server presents.

use std::any::Any;

use fluxmail_engine::{
    Authority, Network as EngineNetwork, NetworkConfig, RemoteError, RemoteErrorKind,
};
use fluxmail_net::{
    self as net, Bypass, CertificateDetails, ConnectError, Network, ProxyChoice, Timeouts, Upgrade,
    describe,
};
use fluxmail_proto::{
    AccountId, CertificateInfo, Endpoint, NewProxy, NewProxyRoute, PinKind, ProxyKind, ProxyMode,
    ProxyTraffic, RevocationPolicy, Security, ServerProtocol, SystemProxy, SystemProxyEntry,
    SystemProxyProblem, SystemProxySource,
};

/// The engine's `Services::network` over the one [`Network`] the whole process shares.
pub(super) struct SharedNetwork(pub(super) Network);

impl EngineNetwork for SharedNetwork {
    fn apply(&self, config: &NetworkConfig) {
        let mut pins = Vec::new();
        let mut key_pins = Vec::new();
        for pin in &config.pins {
            let Some(sha256) = net::parse_sha256(&pin.sha256) else {
                log::warn!(
                    "the pin of {}:{} is not a SHA-256; ignored",
                    pin.host,
                    pin.port
                );
                continue;
            };
            let held = net::Pin {
                host: pin.host.clone(),
                port: pin.port,
                sha256,
            };
            match pin.kind {
                PinKind::Certificate => pins.push(held),
                PinKind::PublicKey => key_pins.push(held),
            }
        }
        let bypass = config
            .bypass
            .iter()
            .filter_map(|rule| match Bypass::parse(rule) {
                Ok(rule) => Some(rule),
                Err(error) => {
                    log::warn!("a proxy bypass rule is ignored: {error}");
                    None
                }
            })
            .collect();
        let proxy = match config.mode {
            ProxyMode::Manual => config.proxy.as_ref().map_or(ProxyChoice::Direct, |proxy| {
                ProxyChoice::Proxy(proxy_of(proxy))
            }),
            ProxyMode::System => ProxyChoice::System,
        };
        let scoped = config
            .accounts
            .iter()
            .map(|(account, route)| {
                let choice = match route {
                    NewProxyRoute::Direct => ProxyChoice::Direct,
                    NewProxyRoute::System => ProxyChoice::System,
                    NewProxyRoute::Proxy(proxy) => ProxyChoice::Proxy(proxy_of(proxy)),
                };
                (account.to_string(), choice)
            })
            .collect();
        self.0.configure(net::NetworkConfig {
            proxy,
            bypass,
            scoped,
            authorities: config.authorities.clone(),
            pins,
            key_pins,
            revocation: match config.revocation {
                RevocationPolicy::Off => net::RevocationPolicy::Off,
                RevocationPolicy::SoftFail => net::RevocationPolicy::SoftFail,
            },
        });
    }

    fn read_authorities(&self, pem: &str) -> Result<Vec<Authority>, String> {
        authorities(pem)
    }

    fn server_certificates(
        &self,
        protocol: ServerProtocol,
        endpoint: &Endpoint,
    ) -> Result<Vec<CertificateInfo>, RemoteError> {
        let upgrade = match (protocol, endpoint.security) {
            (ServerProtocol::Https, _) | (_, Security::Tls) => Upgrade::Implicit,
            (_, Security::Plain) => {
                return Err(RemoteError::new(
                    RemoteErrorKind::Unsupported,
                    "an unencrypted connection presents no certificate",
                ));
            }
            (ServerProtocol::Imap, Security::StartTls) => Upgrade::Imap,
            (ServerProtocol::Pop3, Security::StartTls) => Upgrade::Pop3,
            (ServerProtocol::Smtp, Security::StartTls) => Upgrade::Smtp,
            (ServerProtocol::ManageSieve, Security::StartTls) => Upgrade::ManageSieve,
        };
        let chain = self
            .0
            .peer_certificates(&endpoint.host, endpoint.port, upgrade, Timeouts::default())
            .map_err(|error| {
                let kind = match error {
                    ConnectError::NoTls { .. } => RemoteErrorKind::Protocol,
                    _ => RemoteErrorKind::Unreachable,
                };
                RemoteError::new(kind, error.to_string())
            })?;
        chain
            .iter()
            .map(|der| describe(der).map(info))
            .collect::<Result<_, _>>()
            .map_err(|error| {
                RemoteError::new(
                    RemoteErrorKind::Protocol,
                    format!("the server presented a certificate that cannot be read: {error}"),
                )
            })
    }

    fn check_bypass(&self, rules: &[String]) -> Result<(), String> {
        rules
            .iter()
            .try_for_each(|rule| Bypass::parse(rule).map(drop))
            .map_err(|error| error.to_string())
    }

    fn system_proxy(&self) -> SystemProxy {
        system_proxy_of(self.0.system_proxy())
    }

    fn enter(&self, account: AccountId) -> Box<dyn Any> {
        Box::new(self.0.enter(&account.to_string()))
    }
}

/// The authorities `pem` holds, read as the engine reads them when they are
/// added, so that a person can judge them before that.
pub(crate) fn read_certificates(pem: &str) -> Result<Vec<CertificateInfo>, String> {
    Ok(authorities(pem)?
        .into_iter()
        .map(|authority| authority.info)
        .collect())
}

fn authorities(pem: &str) -> Result<Vec<Authority>, String> {
    net::from_pem(pem)
        .and_then(|certificates| {
            certificates
                .into_iter()
                .map(|der| {
                    net::check_anchor(&der)?;
                    let info = info(describe(&der)?);
                    Ok(Authority { der, info })
                })
                .collect()
        })
        .map_err(|error: net::CertificateError| error.to_string())
}

/// The network layer's form of a proxy the engine holds.
fn proxy_of(proxy: &NewProxy) -> net::Proxy {
    net::Proxy {
        kind: match proxy.kind {
            ProxyKind::Socks5 => net::ProxyKind::Socks5,
            ProxyKind::HttpConnect => net::ProxyKind::HttpConnect,
            ProxyKind::Socks4 => net::ProxyKind::Socks4,
            ProxyKind::Https => net::ProxyKind::Https,
        },
        host: proxy.host.clone(),
        port: proxy.port,
        credentials: proxy.login.as_ref().map(|login| net::ProxyCredentials {
            username: login.username.clone(),
            password: login.password.clone(),
        }),
    }
}

/// What a person is told of the system's proxy: a login stays here.
fn system_proxy_of(found: net::SystemProxy) -> SystemProxy {
    SystemProxy {
        source: match found.source {
            net::SystemProxySource::Environment => SystemProxySource::Environment,
            net::SystemProxySource::Settings => SystemProxySource::Settings,
            net::SystemProxySource::None => SystemProxySource::None,
        },
        proxies: found
            .proxies
            .into_iter()
            .map(|(traffic, proxy)| SystemProxyEntry {
                traffic: match traffic {
                    net::ProxyTraffic::All => ProxyTraffic::All,
                    net::ProxyTraffic::Socks => ProxyTraffic::Socks,
                    net::ProxyTraffic::Https => ProxyTraffic::Https,
                    net::ProxyTraffic::Http => ProxyTraffic::Http,
                },
                kind: match proxy.kind {
                    net::ProxyKind::Socks5 => ProxyKind::Socks5,
                    net::ProxyKind::HttpConnect => ProxyKind::HttpConnect,
                    net::ProxyKind::Socks4 => ProxyKind::Socks4,
                    net::ProxyKind::Https => ProxyKind::Https,
                },
                host: proxy.host,
                port: proxy.port,
            })
            .collect(),
        exceptions: found.exceptions,
        script_ignored: found.script_ignored,
        detection_ignored: found.detection_ignored,
        problem: found.problem.map(|problem| match problem {
            net::SystemProxyProblem::Unsupported => SystemProxyProblem::Unsupported,
            net::SystemProxyProblem::Unreadable => SystemProxyProblem::Unreadable,
            net::SystemProxyProblem::UnusableVariable(name) => {
                SystemProxyProblem::UnusableVariable(name.to_owned())
            }
        }),
    }
}

fn info(details: CertificateDetails) -> CertificateInfo {
    CertificateInfo {
        sha256: details.sha256,
        subject: details.subject,
        issuer: details.issuer,
        not_before: details.not_before,
        not_after: details.not_after,
        names: details
            .names
            .into_iter()
            .map(|name| name.to_ascii_lowercase())
            .collect(),
        public_key_sha256: Some(details.spki_sha256).filter(|digest| !digest.is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Read, Write},
        net::TcpListener,
        sync::Arc,
        thread::{self, JoinHandle},
    };

    use fluxmail_net::{Transport, hex, sha256};
    use fluxmail_proto::{CertificatePin, NewProxy, ProxyLogin};
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    use rustls::{
        ServerConfig, ServerConnection, StreamOwned,
        crypto::ring,
        pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    };

    use super::*;

    fn endpoint(port: u16, security: Security) -> Endpoint {
        Endpoint {
            host: "127.0.0.1".to_owned(),
            port,
            security,
        }
    }

    /// A TLS server with a self-signed certificate for `localhost` that
    /// takes `connections` connections; returns its DER.
    fn serve(connections: usize) -> (u16, Vec<u8>, JoinHandle<()>) {
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let der = certified.cert.der().to_vec();
        let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![der.clone().into()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                    certified.signing_key.serialize_der(),
                )),
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = Arc::new(config);
        let handle = thread::spawn(move || {
            for _ in 0..connections {
                let (tcp, _) = listener.accept().unwrap();
                let mut stream =
                    StreamOwned::new(ServerConnection::new(Arc::clone(&config)).unwrap(), tcp);
                // Ends when the client is done, or refused the certificate.
                let mut sink = [0u8; 1];
                drop(stream.read(&mut sink));
            }
        });
        (port, der, handle)
    }

    /// Whether a TLS client of `network` accepts the server on `port` as
    /// `localhost`.
    fn trusts(network: &Network, port: u16) -> bool {
        let tcp = network
            .connect("127.0.0.1", port, Timeouts::default())
            .unwrap();
        let config = network.tls("localhost", port, None).unwrap();
        let mut transport = Transport::tls(&config, "localhost", tcp).unwrap();
        let handshake = transport.handshake();
        transport.close();
        handshake.is_ok()
    }

    #[test]
    fn the_engines_pins_become_the_networks() {
        let (port, der, server) = serve(2);
        let network = Network::new();
        let engine = SharedNetwork(network.clone());
        assert!(!trusts(&network, port));
        engine.apply(&NetworkConfig {
            pins: vec![
                CertificatePin {
                    host: "localhost".to_owned(),
                    port,
                    kind: PinKind::Certificate,
                    sha256: hex(&sha256(&der)),
                },
                // Not a SHA-256: dropped without taking the others down.
                CertificatePin {
                    host: "other.example".to_owned(),
                    port: 993,
                    kind: PinKind::Certificate,
                    sha256: "not a digest".to_owned(),
                },
            ],
            ..NetworkConfig::default()
        });
        assert!(trusts(&network, port));
        server.join().unwrap();
    }

    #[test]
    fn the_engines_proxy_becomes_the_networks() {
        let network = Network::new();
        let engine = SharedNetwork(network.clone());
        engine.apply(&NetworkConfig {
            proxy: Some(NewProxy {
                kind: ProxyKind::Socks5,
                host: "proxy.example".to_owned(),
                port: 1080,
                login: Some(ProxyLogin {
                    username: "ada".to_owned(),
                    password: "hunter2".to_owned(),
                }),
            }),
            ..NetworkConfig::default()
        });
        assert_eq!(
            network.proxy(),
            ProxyChoice::Proxy(net::Proxy {
                kind: net::ProxyKind::Socks5,
                host: "proxy.example".to_owned(),
                port: 1080,
                credentials: Some(net::ProxyCredentials {
                    username: "ada".to_owned(),
                    password: "hunter2".to_owned(),
                }),
            })
        );
        engine.apply(&NetworkConfig::default());
        assert_eq!(network.proxy(), ProxyChoice::Direct);
    }

    #[test]
    fn modes_bypass_rules_and_accounts_become_the_networks() {
        let network = Network::new();
        let engine = SharedNetwork(network.clone());
        let account = AccountId::new(7);
        engine.apply(&NetworkConfig {
            proxy: Some(NewProxy {
                kind: ProxyKind::Socks4,
                host: "proxy.example".to_owned(),
                port: 1080,
                login: None,
            }),
            bypass: vec![
                "intranet.example".to_owned(),
                "10.0.0.0/8".to_owned(),
                // Unreadable: dropped without taking the others down.
                "not a rule".to_owned(),
            ],
            accounts: vec![(account, NewProxyRoute::Direct)],
            ..NetworkConfig::default()
        });
        let routed = network.route("mail.example").unwrap().unwrap();
        assert_eq!(routed.kind, net::ProxyKind::Socks4);
        assert_eq!(network.route("intranet.example").unwrap(), None);
        assert_eq!(network.route("10.1.2.3").unwrap(), None);
        {
            let _scope = engine.enter(account);
            assert_eq!(network.route("mail.example").unwrap(), None);
        }
        assert_eq!(network.route("mail.example").unwrap(), Some(routed));
        assert!(engine.check_bypass(&["not a rule".to_owned()]).is_err());
        assert!(engine.check_bypass(&[".example.com".to_owned()]).is_ok());
    }

    #[test]
    fn a_login_in_the_systems_proxy_is_not_told() {
        let told = system_proxy_of(net::SystemProxy {
            source: net::SystemProxySource::Environment,
            proxies: vec![(
                net::ProxyTraffic::All,
                net::Proxy {
                    kind: net::ProxyKind::Socks5,
                    host: "proxy.example".to_owned(),
                    port: 1080,
                    credentials: Some(net::ProxyCredentials {
                        username: "ada".to_owned(),
                        password: "hunter2".to_owned(),
                    }),
                },
            )],
            exceptions: Vec::new(),
            script_ignored: false,
            detection_ignored: false,
            problem: None,
        });
        assert_eq!(told.proxies[0].host, "proxy.example");
        let told = format!("{told:?}");
        assert!(!told.contains("ada") && !told.contains("hunter2"));
    }

    #[test]
    fn authorities_are_read_with_what_identifies_them() {
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let authority = params.self_signed(&key).unwrap();
        let engine = SharedNetwork(Network::new());

        let read = engine.read_authorities(&authority.pem()).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].der, authority.der().to_vec());
        assert_eq!(read[0].info.sha256, hex(&sha256(authority.der())));

        assert!(engine.read_authorities("not a certificate").is_err());
        let garbled = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        assert!(engine.read_authorities(garbled).is_err());
    }

    #[test]
    fn a_servers_certificate_is_shown_without_being_trusted() {
        let (port, der, server) = serve(1);
        let engine = SharedNetwork(Network::new());
        let shown = engine
            .server_certificates(ServerProtocol::Https, &endpoint(port, Security::Tls))
            .unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].sha256, hex(&sha256(&der)));
        assert_eq!(shown[0].names, ["localhost"]);
        server.join().unwrap();
    }

    #[test]
    fn only_an_encrypted_endpoint_has_a_certificate_to_show() {
        let engine = SharedNetwork(Network::new());
        let error = engine
            .server_certificates(ServerProtocol::Imap, &endpoint(143, Security::Plain))
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unsupported);

        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let error = engine
            .server_certificates(ServerProtocol::Smtp, &endpoint(port, Security::Tls))
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    }

    /// A server that closes after its greeting does not agree to TLS.
    #[test]
    fn a_server_that_will_not_start_tls_is_a_protocol_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || -> io::Result<()> {
            let (mut tcp, _) = listener.accept()?;
            tcp.write_all(b"+OK ready\r\n")?;
            let mut line = [0u8; 6];
            tcp.read_exact(&mut line)?;
            tcp.write_all(b"-ERR no TLS\r\n")
        });
        let engine = SharedNetwork(Network::new());
        let error = engine
            .server_certificates(ServerProtocol::Pop3, &endpoint(port, Security::StartTls))
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        server.join().unwrap().unwrap();
    }
}
