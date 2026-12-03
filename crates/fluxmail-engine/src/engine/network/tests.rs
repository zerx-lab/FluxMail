use fluxmail_proto::{
    CertificateInfo, CertificatePin, Command, Endpoint, Event, Failure, FailureKind,
    NetworkSettings, NewProxy, Proxy, ProxyKind, ProxyLogin, Query, Response, Security,
    ServerProtocol,
};

use crate::testing::{Fixture, authority, manual_sync};
use crate::{Engine, Error, RemoteError, RemoteErrorKind, SecretSlot, Secrets, Storage};

const SHA: &str = "AB";

fn engine(fx: &Fixture) -> Engine {
    Engine::new(fx.services(), manual_sync(10))
}

fn settings(engine: &Engine) -> NetworkSettings {
    match engine.query(Query::NetworkSettings).unwrap() {
        Response::NetworkSettings(settings) => settings,
        other => panic!("{other:?}"),
    }
}

fn kind(error: Error) -> FailureKind {
    Failure::from(error).kind
}

fn proxy(login: Option<(&str, &str)>) -> NewProxy {
    NewProxy {
        kind: ProxyKind::Socks5,
        host: "proxy.example.com".to_owned(),
        port: 1080,
        login: login.map(|(username, password)| ProxyLogin {
            username: username.to_owned(),
            password: password.to_owned(),
        }),
    }
}

fn digest(byte: &str) -> String {
    byte.repeat(32)
}

#[test]
fn a_proxy_is_kept_applied_and_announced_with_its_password_in_the_secret_store() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let events = engine.subscribe();
    let applied = fx.network.applications();

    engine
        .execute(Command::SetProxy {
            proxy: Some(proxy(Some(("ada", "hunter2")))),
        })
        .unwrap();

    let expected = Proxy {
        kind: ProxyKind::Socks5,
        host: "proxy.example.com".to_owned(),
        port: 1080,
        username: Some("ada".to_owned()),
    };
    let kept = settings(&engine);
    assert_eq!(kept.proxy.as_ref(), Some(&expected));
    assert_eq!(
        fx.secrets
            .get(SecretSlot::ProxyPassword)
            .unwrap()
            .as_deref(),
        Some("hunter2")
    );
    assert_eq!(fx.network.applications(), applied + 1);
    assert_eq!(
        fx.network.applied().unwrap().proxy,
        Some(proxy(Some(("ada", "hunter2"))))
    );
    let Event::NetworkSettingsChanged(announced) = events.try_recv().unwrap() else {
        panic!("expected NetworkSettingsChanged");
    };
    assert_eq!(announced, kept);
    // The password is not part of anything a client reads.
    assert!(!format!("{kept:?}").contains("hunter2"));

    engine.execute(Command::SetProxy { proxy: None }).unwrap();
    assert_eq!(settings(&engine).proxy, None);
    assert_eq!(fx.secrets.get(SecretSlot::ProxyPassword).unwrap(), None);
    assert_eq!(fx.network.applied().unwrap().proxy, None);
}

#[test]
fn a_proxy_without_a_login_forgets_an_earlier_password() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    engine
        .execute(Command::SetProxy {
            proxy: Some(proxy(Some(("ada", "hunter2")))),
        })
        .unwrap();
    engine
        .execute(Command::SetProxy {
            proxy: Some(proxy(None)),
        })
        .unwrap();
    assert_eq!(settings(&engine).proxy.unwrap().username, None);
    assert_eq!(fx.secrets.get(SecretSlot::ProxyPassword).unwrap(), None);
    assert_eq!(fx.network.applied().unwrap().proxy, Some(proxy(None)));
}

#[test]
fn a_proxy_that_cannot_work_is_refused_before_anything_is_kept() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let events = engine.subscribe();
    let applied = fx.network.applications();
    let bad = [
        NewProxy {
            host: String::new(),
            ..proxy(None)
        },
        NewProxy {
            host: "proxy example.com".to_owned(),
            ..proxy(None)
        },
        NewProxy {
            port: 0,
            ..proxy(None)
        },
        proxy(Some(("", "pw"))),
        proxy(Some(("ada", ""))),
    ];
    for proxy in bad {
        let error = engine
            .execute(Command::SetProxy { proxy: Some(proxy) })
            .unwrap_err();
        assert_eq!(kind(error), FailureKind::InvalidInput);
    }
    assert_eq!(settings(&engine), NetworkSettings::default());
    assert_eq!(fx.secrets.get(SecretSlot::ProxyPassword).unwrap(), None);
    assert_eq!(fx.network.applications(), applied);
    assert!(events.try_recv().is_err());
}

#[test]
fn stored_settings_reach_the_network_layer_when_the_engine_starts() {
    let fx = Fixture::new();
    let mut storage = fx.storage.clone();
    storage
        .set_proxy(Some(&Proxy {
            kind: ProxyKind::HttpConnect,
            host: "proxy.example.com".to_owned(),
            port: 3128,
            username: Some("ada".to_owned()),
        }))
        .unwrap();
    storage.put_authority(&authority("Example CA")).unwrap();
    storage
        .put_pin(&CertificatePin {
            host: "mail.example.com".to_owned(),
            port: 993,
            sha256: digest(SHA),
        })
        .unwrap();
    fx.secrets
        .set(SecretSlot::ProxyPassword, "hunter2")
        .unwrap();

    let _engine = engine(&fx);

    let applied = fx.network.applied().unwrap();
    assert_eq!(
        applied.proxy,
        Some(NewProxy {
            kind: ProxyKind::HttpConnect,
            host: "proxy.example.com".to_owned(),
            port: 3128,
            login: Some(ProxyLogin {
                username: "ada".to_owned(),
                password: "hunter2".to_owned(),
            }),
        })
    );
    assert_eq!(applied.authorities, vec![b"Example CA".to_vec()]);
    assert_eq!(applied.pins.len(), 1);
}

#[test]
fn pins_are_normalized_replaced_and_removed() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let events = engine.subscribe();

    let colons = ["ab"; 32].join(":");
    engine
        .execute(Command::PinCertificate {
            host: "Mail.Example.COM.".to_owned(),
            port: 993,
            sha256: colons,
        })
        .unwrap();
    assert_eq!(
        settings(&engine).pins,
        vec![CertificatePin {
            host: "mail.example.com".to_owned(),
            port: 993,
            sha256: digest(SHA),
        }]
    );
    assert!(matches!(
        events.try_recv().unwrap(),
        Event::NetworkSettingsChanged(_)
    ));

    // The same server again replaces the pin; another port is another pin.
    engine
        .execute(Command::PinCertificate {
            host: "mail.example.com".to_owned(),
            port: 993,
            sha256: digest("cd"),
        })
        .unwrap();
    engine
        .execute(Command::PinCertificate {
            host: "[::1]".to_owned(),
            port: 143,
            sha256: digest("ef"),
        })
        .unwrap();
    let pins = settings(&engine).pins;
    assert_eq!(pins.len(), 2);
    assert_eq!(pins.first().unwrap().sha256, digest("CD"));
    assert_eq!(pins.last().unwrap().host, "::1");
    assert_eq!(fx.network.applied().unwrap().pins, pins);

    engine
        .execute(Command::UnpinCertificate {
            host: "MAIL.example.com".to_owned(),
            port: 993,
        })
        .unwrap();
    assert_eq!(settings(&engine).pins.len(), 1);
    let error = engine
        .execute(Command::UnpinCertificate {
            host: "mail.example.com".to_owned(),
            port: 993,
        })
        .unwrap_err();
    assert!(matches!(error, Error::PinNotFound { .. }));
    assert_eq!(kind(error), FailureKind::NotFound);
}

#[test]
fn a_pin_needs_a_whole_fingerprint_and_a_real_server() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let applied = fx.network.applications();
    let bad = [
        ("mail.example.com", 993, "AB".repeat(31)),
        ("mail.example.com", 993, format!("{}ZZ", "AB".repeat(31))),
        ("mail.example.com", 993, String::new()),
        ("", 993, digest("AB")),
        ("mail.example.com", 0, digest("AB")),
    ];
    for (host, port, sha256) in bad {
        let error = engine
            .execute(Command::PinCertificate {
                host: host.to_owned(),
                port,
                sha256,
            })
            .unwrap_err();
        assert_eq!(kind(error), FailureKind::InvalidInput);
    }
    assert_eq!(settings(&engine).pins, Vec::new());
    assert_eq!(fx.network.applications(), applied);
}

#[test]
fn authorities_are_kept_in_order_without_duplicates_and_removed_by_fingerprint() {
    let fx = Fixture::new();
    let engine = engine(&fx);

    engine
        .execute(Command::AddTrustedCertificate {
            pem: "Root A\nRoot B\n".to_owned(),
        })
        .unwrap();
    engine
        .execute(Command::AddTrustedCertificate {
            pem: "Root A".to_owned(),
        })
        .unwrap();
    let infos: Vec<CertificateInfo> = settings(&engine).authorities;
    assert_eq!(
        infos
            .iter()
            .map(|info| info.subject.as_str())
            .collect::<Vec<_>>(),
        ["CN=Root A", "CN=Root B"]
    );
    assert_eq!(
        fx.network.applied().unwrap().authorities,
        vec![b"Root A".to_vec(), b"Root B".to_vec()]
    );

    let first = infos.first().unwrap().sha256.to_lowercase();
    engine
        .execute(Command::RemoveTrustedCertificate { sha256: first })
        .unwrap();
    assert_eq!(settings(&engine).authorities.len(), 1);
    assert_eq!(
        fx.network.applied().unwrap().authorities,
        vec![b"Root B".to_vec()]
    );
    let error = engine
        .execute(Command::RemoveTrustedCertificate {
            sha256: infos.first().unwrap().sha256.clone(),
        })
        .unwrap_err();
    assert_eq!(kind(error), FailureKind::NotFound);
}

#[test]
fn text_without_a_usable_certificate_adds_nothing() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let events = engine.subscribe();
    let applied = fx.network.applications();

    // One bad certificate refuses the whole text, even after a good one.
    for pem in ["Root A\nBAD Root B", "  \n"] {
        let error = engine
            .execute(Command::AddTrustedCertificate {
                pem: pem.to_owned(),
            })
            .unwrap_err();
        assert!(matches!(error, Error::InvalidCertificate(_)), "{pem:?}");
        assert_eq!(kind(error), FailureKind::InvalidInput);
    }
    assert_eq!(settings(&engine).authorities, Vec::new());
    assert_eq!(fx.network.applications(), applied);
    assert!(events.try_recv().is_err());
    let error = engine
        .execute(Command::RemoveTrustedCertificate {
            sha256: "not hex".to_owned(),
        })
        .unwrap_err();
    assert_eq!(kind(error), FailureKind::InvalidInput);
}

#[test]
fn a_servers_certificates_are_read_through_the_protocol_that_upgrades_to_tls() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let chain = vec![CertificateInfo {
        sha256: digest("AB"),
        subject: "CN=mail.example.com".to_owned(),
        issuer: "CN=Example CA".to_owned(),
        not_before: 1,
        not_after: 2,
        names: vec!["mail.example.com".to_owned()],
    }];
    fx.network.present("mail.example.com", chain.clone());
    let endpoint = Endpoint {
        host: "mail.example.com".to_owned(),
        port: 4190,
        security: Security::StartTls,
    };

    let answer = engine
        .query(Query::ServerCertificate {
            protocol: ServerProtocol::ManageSieve,
            endpoint: endpoint.clone(),
        })
        .unwrap();
    assert_eq!(answer, Response::ServerCertificate(chain));
    assert_eq!(
        fx.network.inspected(),
        vec![(ServerProtocol::ManageSieve, endpoint)]
    );

    let down = Endpoint {
        host: "down.example.com".to_owned(),
        port: 993,
        security: Security::Tls,
    };
    let error = engine
        .query(Query::ServerCertificate {
            protocol: ServerProtocol::Imap,
            endpoint: down,
        })
        .unwrap_err();
    assert_eq!(kind(error), FailureKind::Unavailable);

    let empty = Endpoint {
        host: String::new(),
        port: 993,
        security: Security::Tls,
    };
    let inspected = fx.network.inspected().len();
    let error = engine
        .query(Query::ServerCertificate {
            protocol: ServerProtocol::Imap,
            endpoint: empty,
        })
        .unwrap_err();
    assert_eq!(kind(error), FailureKind::InvalidInput);
    assert_eq!(fx.network.inspected().len(), inspected);
}

#[test]
fn an_untrusted_certificate_is_its_own_failure_and_keeps_the_fingerprint() {
    let fingerprint = digest("AB");
    let error = Error::from(RemoteError::new(
        RemoteErrorKind::UntrustedCertificate,
        format!("the server's certificate is not trusted (SHA-256 {fingerprint}): UnknownIssuer"),
    ));
    let failure = Failure::from(error);
    assert_eq!(failure.kind, FailureKind::UntrustedCertificate);
    assert!(
        failure.message.contains(&fingerprint),
        "{}",
        failure.message
    );
    assert!(
        !RemoteError::new(RemoteErrorKind::UntrustedCertificate, "").is_refusal(),
        "a pin is the remedy, not a different request"
    );
}
