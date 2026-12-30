use fluxmail_proto::{
    AccountId, CertificateInfo, CertificatePin, Command, Endpoint, Event, Failure, FailureKind,
    NetworkSettings, NewProxy, NewProxyRoute, Proxy, ProxyKind, ProxyLogin, ProxyMode, Query,
    Response, RevocationPolicy, Security, ServerProtocol,
};

use crate::testing::{Fixture, authority, manual_sync, settings as imap_account};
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

/// SOCKS4 knows a user id and no password: none is asked for or kept, and
/// the user id still reaches the network layer.
#[test]
fn a_socks4_user_id_needs_no_password() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let socks4 = NewProxy {
        kind: ProxyKind::Socks4,
        ..proxy(Some(("ada", "")))
    };
    engine
        .execute(Command::SetProxy {
            proxy: Some(socks4.clone()),
        })
        .unwrap();
    assert_eq!(
        settings(&engine).proxy.unwrap().username.as_deref(),
        Some("ada")
    );
    assert_eq!(fx.secrets.get(SecretSlot::ProxyPassword).unwrap(), None);
    assert_eq!(fx.network.applied().unwrap().proxy, Some(socks4));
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
            kind: fluxmail_proto::PinKind::Certificate,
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
            kind: fluxmail_proto::PinKind::Certificate,
            sha256: digest(SHA),
        }]
    );
    assert!(matches!(
        events.try_recv().unwrap(),
        Event::NetworkSettingsChanged(_)
    ));

    // The same server again adds a pin (rotation); another port is another
    // server.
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
    engine
        .execute(Command::PinPublicKey {
            host: "mail.example.com".to_owned(),
            port: 993,
            sha256: digest("12"),
        })
        .unwrap();
    let pins = settings(&engine).pins;
    assert_eq!(pins.len(), 4);
    assert_eq!(pins[1].sha256, digest("CD"));
    assert_eq!(pins[2].host, "::1");
    assert_eq!(
        pins.last().unwrap().kind,
        fluxmail_proto::PinKind::PublicKey
    );
    assert_eq!(fx.network.applied().unwrap().pins, pins);

    // One pin goes, the rotation keeps the others.
    engine
        .execute(Command::RemovePin {
            host: "MAIL.example.com".to_owned(),
            port: 993,
            sha256: digest("cd"),
        })
        .unwrap();
    assert_eq!(settings(&engine).pins.len(), 3);
    let error = engine
        .execute(Command::RemovePin {
            host: "mail.example.com".to_owned(),
            port: 993,
            sha256: digest("cd"),
        })
        .unwrap_err();
    assert!(matches!(error, Error::PinNotFound { .. }));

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
        public_key_sha256: Some("CD".repeat(32)),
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
            account: None,
        })
        .unwrap();
    assert_eq!(answer, Response::ServerCertificate(chain));
    assert_eq!(
        fx.network.inspected(),
        vec![(ServerProtocol::ManageSieve, endpoint, None)]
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
            account: None,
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
            account: None,
        })
        .unwrap_err();
    assert_eq!(kind(error), FailureKind::InvalidInput);
    assert_eq!(fx.network.inspected().len(), inspected);
}

#[test]
fn a_certificate_is_read_by_the_route_of_the_account_it_is_for() {
    let fx = Fixture::new();
    let ada = fx.configured_account("ada@example.com").id;
    let engine = engine(&fx);
    fx.network
        .present("mail.example.com", vec![authority("mail").info]);
    let endpoint = Endpoint {
        host: "mail.example.com".to_owned(),
        port: 993,
        security: Security::Tls,
    };
    let lookup = |account| {
        engine.query(Query::ServerCertificate {
            protocol: ServerProtocol::Imap,
            endpoint: endpoint.clone(),
            account: Some(account),
        })
    };

    lookup(ada).unwrap();
    assert_eq!(
        fx.network.inspected(),
        vec![(ServerProtocol::Imap, endpoint.clone(), Some(ada))]
    );

    // An account that is not there names no route: nothing is connected to.
    let gone = AccountId::new(ada.get() + 1);
    let error = lookup(gone).unwrap_err();
    assert!(matches!(error, Error::AccountNotFound(id) if id == gone));
    assert_eq!(kind(error), FailureKind::NotFound);
    assert_eq!(fx.network.inspected().len(), 1);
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

#[test]
fn mode_bypass_rules_and_revocation_are_kept_applied_and_checked() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let events = engine.subscribe();

    engine
        .execute(Command::SetProxyMode {
            mode: ProxyMode::System,
        })
        .unwrap();
    engine
        .execute(Command::SetProxyBypass {
            rules: vec![" .example.com ".to_owned(), "10.0.0.0/8".to_owned()],
        })
        .unwrap();
    engine
        .execute(Command::SetRevocationPolicy {
            policy: RevocationPolicy::Off,
        })
        .unwrap();

    let kept = settings(&engine);
    assert_eq!(kept.mode, ProxyMode::System);
    assert_eq!(kept.bypass, [".example.com", "10.0.0.0/8"]);
    assert_eq!(kept.revocation, RevocationPolicy::Off);
    let applied = fx.network.applied().unwrap();
    assert_eq!(applied.mode, ProxyMode::System);
    assert_eq!(applied.bypass, kept.bypass);
    assert_eq!(applied.revocation, RevocationPolicy::Off);
    for _ in 0..3 {
        assert!(matches!(
            events.try_recv().unwrap(),
            Event::NetworkSettingsChanged(_)
        ));
    }

    // A list with one unreadable rule is refused whole.
    let error = engine
        .execute(Command::SetProxyBypass {
            rules: vec!["a.example".to_owned(), "BAD rule".to_owned()],
        })
        .unwrap_err();
    assert!(matches!(error, Error::InvalidBypass(_)));
    assert_eq!(kind(error), FailureKind::InvalidInput);
    assert_eq!(settings(&engine).bypass, kept.bypass);
    assert!(events.try_recv().is_err());
}

#[test]
fn an_accounts_own_proxy_keeps_its_password_in_the_secret_store_and_goes_with_the_account() {
    let fx = Fixture::new();
    let account = fx.configured_account("ada@example.com");
    let engine = engine(&fx);
    let slot = SecretSlot::AccountProxyPassword(account.id);

    engine
        .execute(Command::SetAccountProxy {
            account: account.id,
            route: Some(NewProxyRoute::Proxy(proxy(Some(("ada", "hunter2"))))),
        })
        .unwrap();
    let kept = settings(&engine);
    assert_eq!(kept.accounts.len(), 1);
    assert_eq!(kept.accounts[0].account, account.id);
    assert!(!format!("{kept:?}").contains("hunter2"));
    assert_eq!(fx.secrets.get(slot).unwrap().as_deref(), Some("hunter2"));
    assert_eq!(
        fx.network.applied().unwrap().accounts,
        [(
            account.id,
            NewProxyRoute::Proxy(proxy(Some(("ada", "hunter2"))))
        )]
    );

    // A route without a login forgets the password; the global proxy is untouched.
    engine
        .execute(Command::SetAccountProxy {
            account: account.id,
            route: Some(NewProxyRoute::Direct),
        })
        .unwrap();
    assert_eq!(fx.secrets.get(slot).unwrap(), None);
    assert_eq!(settings(&engine).proxy, None);

    engine
        .execute(Command::SetAccountProxy {
            account: account.id,
            route: Some(NewProxyRoute::Proxy(proxy(Some(("ada", "hunter2"))))),
        })
        .unwrap();
    engine
        .execute(Command::SetAccountProxy {
            account: account.id,
            route: None,
        })
        .unwrap();
    assert!(settings(&engine).accounts.is_empty());
    assert_eq!(fx.secrets.get(slot).unwrap(), None);

    engine
        .execute(Command::SetAccountProxy {
            account: account.id,
            route: Some(NewProxyRoute::Proxy(proxy(Some(("ada", "hunter2"))))),
        })
        .unwrap();
    engine
        .execute(Command::RemoveAccount { id: account.id })
        .unwrap();
    assert!(settings(&engine).accounts.is_empty());
    assert_eq!(fx.secrets.get(slot).unwrap(), None);

    let error = engine
        .execute(Command::SetAccountProxy {
            account: account.id,
            route: Some(NewProxyRoute::System),
        })
        .unwrap_err();
    assert_eq!(kind(error), FailureKind::NotFound);
}

#[test]
fn a_login_being_tried_goes_through_the_accounts_network_scope() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com");
    let engine = engine(&fx);
    engine
        .execute(Command::ConfigureAccount {
            id: account.id,
            settings: imap_account(),
            secret: Some("wrong".to_owned()),
        })
        .unwrap_err();
    // Nothing was kept, so no sync thread ran: the trial itself entered.
    assert_eq!(fx.network.entered(), [account.id]);
}

#[test]
fn an_accounts_sync_thread_works_in_the_accounts_network_scope() {
    let fx = Fixture::new();
    let account = fx.configured_account("ada@example.com");
    let _engine = engine(&fx);
    for _ in 0..500 {
        if fx.network.entered().contains(&account.id) {
            return;
        }
        std::thread::park_timeout(std::time::Duration::from_millis(10));
    }
    panic!("the sync thread never entered the account's scope");
}
