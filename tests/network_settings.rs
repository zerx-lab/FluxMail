// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

//! The network settings and the changes that wait for a server, driven as a
//! user drives them on the real engine and a real SQLite file. Certificates
//! come from a TLS server on this machine.

use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use fluxmail_engine::{OpKind, Storage};
use fluxmail_proto::{
    AccountId, Auth, EmailAddress, Endpoint, ImapSettings, NewAccount, PinKind, Proxy, ProxyKind,
    ProxyMode, ProxyRoute, Security, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    platform::{Idiom, Os},
    prelude::{Size, px},
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair};
use rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    crypto::ring,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
};
use tempfile::tempdir;

const ADA: &str = "ada@example.com";
const HOST: &str = "label:Proxy host";
const PORT: &str = "label:Proxy port";
const BYPASS: &str = "label:Connect directly to";
const USE: &str = "role:button[Use this proxy]";
const COMPARED: &str = "role:switch[The fingerprint matches]";
const TRUST: &str = "role:button[Trust this certificate]";
const GONE: Duration = Duration::from_secs(5);

fn storage(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

fn account(storage: &mut SqliteStorage) -> AccountId {
    storage
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse(ADA).unwrap(),
        })
        .unwrap()
        .0
        .id
}

fn start(os: Os, idiom: Idiom, dir: &Path) -> Headless {
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    if idiom == Idiom::Desktop {
        config.viewport = Size::new(px(1200.0), px(800.0));
    }
    config.data_dir = Some(dir.to_owned());
    config.environment.os = os;
    config.environment.idiom = idiom;
    Headless::start(config).unwrap()
}

/// The network settings on a desktop without accounts.
fn desktop(dir: &Path) -> Headless {
    let mut app = start(Os::MacOs, Idiom::Desktop, dir);
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:button[Settings]").unwrap();
    app.press("role:tab[Network]").unwrap();
    app.wait_for("role:radio[Direct]").unwrap();
    app
}

/// The network settings on a phone with Ada's account.
fn phone(dir: &Path) -> Headless {
    let mut app = start(Os::Android, Idiom::Phone, dir);
    app.wait_for("label:Search mail").unwrap();
    app.press("role:tab[Settings]").unwrap();
    app.press("role:button[Network]").unwrap();
    app.wait_for("role:radio[Direct]").unwrap();
    app
}

fn answer(app: &mut Headless, button: &'static str) {
    app.on_dialog(move |_| DialogAnswer::Press(button.to_owned()));
}

/// A self-signed certificate of `key`: its DER, and a server's TLS setup
/// with it. Each has a serial number of its own.
fn certificate(key: &KeyPair) -> (Vec<u8>, Arc<ServerConfig>) {
    let certificate = CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .unwrap()
        .self_signed(key)
        .unwrap();
    let der = certificate.der().to_vec();
    let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![der.clone().into()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )
        .unwrap();
    (der, Arc::new(config))
}

/// A TLS server with a self-signed certificate that says nothing. It ends
/// with the test process.
struct SelfSigned {
    port: u16,
    der: Vec<u8>,
    config: Arc<Mutex<Arc<ServerConfig>>>,
}

impl SelfSigned {
    fn start(key: &KeyPair) -> Self {
        let (der, config) = certificate(key);
        let config = Arc::new(Mutex::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let current = Arc::clone(&config);
        thread::spawn(move || {
            while let Ok((tcp, _)) = listener.accept() {
                let config = Arc::clone(&current.lock().unwrap());
                let connection = ServerConnection::new(config).unwrap();
                // Ends when the client is done, or refused the certificate.
                drop(StreamOwned::new(connection, tcp).read(&mut [0_u8; 1]));
            }
        });
        Self { port, der, config }
    }

    /// Presents a new certificate of `key` from now on.
    fn renew(&mut self, key: &KeyPair) {
        let (der, config) = certificate(key);
        assert_ne!(der, self.der);
        self.der = der;
        *self.config.lock().unwrap() = config;
    }
}

fn sha256(der: &[u8]) -> String {
    fluxmail_net::hex(&fluxmail_net::sha256(der))
}

/// The fingerprint as it is shown: in pairs.
fn shown(sha256: &str) -> String {
    sha256
        .as_bytes()
        .chunks(2)
        .map(|pair| std::str::from_utf8(pair).unwrap())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_phone_sets_a_custom_proxy_and_forgets_it_only_after_asking() {
    let dir = tempdir().unwrap();
    account(&mut storage(dir.path()));
    let mut app = phone(dir.path());
    assert_eq!(app.screen().count(HOST).unwrap(), 0);

    app.press("role:radio[Custom proxy]").unwrap();
    app.wait_for(HOST).unwrap();
    app.press(USE).unwrap();
    app.wait_for("Enter the proxy’s host.").unwrap();
    app.type_text(HOST, "proxy.example.com").unwrap();
    app.type_text(PORT, "1080").unwrap();
    app.type_text("label:Proxy username", "ada").unwrap();
    app.press(USE).unwrap();
    app.wait_for("text:/^Enter the proxy password/").unwrap();
    app.type_text("label:Proxy password", "hunter2").unwrap();
    app.type_text(BYPASS, ".example.com, 10.0.0.0/8").unwrap();
    app.press(USE).unwrap();
    app.wait_for("role:button[Save proxy]").unwrap();
    // The password is kept by the engine, not by the form.
    app.wait_until("the password field emptying", GONE, |screen| {
        screen
            .input_text("label:Proxy password")
            .is_ok_and(|text| text.unwrap_or_default().is_empty())
    })
    .unwrap();

    answer(&mut app, "Cancel");
    app.press("role:radio[Direct]").unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    app.wait_for(HOST).unwrap();
    {
        let kept = storage(dir.path()).network().unwrap();
        assert_eq!(
            kept.proxy,
            Some(Proxy {
                kind: ProxyKind::Socks5,
                host: "proxy.example.com".to_owned(),
                port: 1080,
                username: Some("ada".to_owned()),
            })
        );
        assert_eq!(kept.options.bypass, [".example.com", "10.0.0.0/8"]);
    }

    answer(&mut app, "Forget and connect directly");
    app.press("role:radio[Direct]").unwrap();
    app.wait_for_gone(HOST, GONE).unwrap();
    drop(app);
    let kept = storage(dir.path()).network().unwrap();
    assert_eq!(kept.proxy, None);
    assert_eq!(kept.options.mode, ProxyMode::Manual);
}

#[test]
fn a_refused_bypass_rule_changes_nothing_and_edits_are_not_lost_silently() {
    let dir = tempdir().unwrap();
    let mut app = desktop(dir.path());
    app.press("role:radio[Follow system]").unwrap();
    // Whatever this machine has set, the page says what it found.
    app.wait_for("role:button[Check again]").unwrap();

    app.press("role:radio[Custom proxy]").unwrap();
    app.type_text(HOST, "proxy.example.com").unwrap();
    app.type_text(PORT, "3128").unwrap();
    app.type_text(BYPASS, "10.0.0.0/99").unwrap();
    app.press(USE).unwrap();
    app.wait_for("role:alert").unwrap();
    let kept = storage(dir.path()).network().unwrap();
    assert_eq!(kept.proxy, None);
    assert_eq!(kept.options.mode, ProxyMode::System);

    answer(&mut app, "Cancel");
    app.press("role:tab[Appearance]").unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    assert_eq!(
        app.screen().input_text(HOST).unwrap(),
        Some("proxy.example.com")
    );
    answer(&mut app, "Discard changes");
    app.press("role:tab[Appearance]").unwrap();
    app.wait_for_gone(HOST, GONE).unwrap();
}

#[test]
fn an_account_connects_through_its_own_proxy() {
    let dir = tempdir().unwrap();
    let ada = account(&mut storage(dir.path()));
    let mut app = phone(dir.path());
    let route = format!("role:button[Connection for {ADA}]");

    app.press(&route).unwrap();
    app.press("role:menuitemradio[Custom proxy]").unwrap();
    app.wait_for(HOST).unwrap();
    app.type_text(HOST, "work.example.com").unwrap();
    // Leaving with edits asks; keeping them keeps the dialog.
    answer(&mut app, "Cancel");
    app.press("role:button[Close]").unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    app.type_text(PORT, "8080").unwrap();
    app.press("role:button[Save proxy]").unwrap();
    app.wait_for_gone(HOST, GONE).unwrap();
    app.wait_for("work.example.com:8080").unwrap();
    let routes = storage(dir.path()).network().unwrap().account_proxies;
    let [own] = routes.as_slice() else {
        panic!("expected one route, got {routes:?}");
    };
    assert_eq!(own.account, ada);
    assert!(matches!(&own.route, ProxyRoute::Proxy(proxy) if proxy.port == 8080));

    answer(&mut app, "Forget proxy");
    app.press(&route).unwrap();
    app.press("role:menuitemradio[Same as FluxMail]").unwrap();
    app.wait_for_gone("work.example.com:8080", GONE).unwrap();
    assert!(
        storage(dir.path())
            .network()
            .unwrap()
            .account_proxies
            .is_empty()
    );
}

#[test]
fn a_refused_certificate_leads_to_its_fingerprint_and_is_trusted_only_after_comparing() {
    let dir = tempdir().unwrap();
    let SelfSigned { port, der, .. } = SelfSigned::start(&KeyPair::generate().unwrap());
    let digest = sha256(&der);
    let mut app = start(Os::Android, Idiom::Phone, dir.path());
    app.wait_for("Welcome to FluxMail").unwrap();
    app.press("role:button[Other email]").unwrap();
    app.type_text("label:Email address", ADA).unwrap();
    app.press("role:button[Continue]").unwrap();
    app.wait_for("No server settings were found. Fill in the details below.")
        .unwrap();
    app.type_text("label:Password", "secret").unwrap();
    app.type_text("label:Incoming host", "127.0.0.1").unwrap();
    app.clear("label:Incoming port").unwrap();
    app.type_text("label:Incoming port", &port.to_string())
        .unwrap();
    app.type_text("label:Outgoing host", "127.0.0.1").unwrap();
    app.press("role:button[Add]").unwrap();

    app.wait_for("role:button[Check certificate]").unwrap();
    app.press("role:button[Check certificate]").unwrap();
    app.wait_for(&shown(&digest)).unwrap();
    assert!(!app.screen().enabled(TRUST).unwrap());

    // Cancelling trusts nothing and keeps the account form.
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(TRUST, GONE).unwrap();
    assert!(storage(dir.path()).network().unwrap().pins.is_empty());
    assert_eq!(
        app.screen().input_text("label:Incoming host").unwrap(),
        Some("127.0.0.1")
    );

    app.press("role:button[Check certificate]").unwrap();
    app.wait_for(COMPARED).unwrap();
    app.press(COMPARED).unwrap();
    app.press(TRUST).unwrap();
    app.wait_for_gone(TRUST, GONE).unwrap();
    let pins = storage(dir.path()).network().unwrap().pins;
    let [pin] = pins.as_slice() else {
        panic!("expected one pin, got {pins:?}");
    };
    assert_eq!((pin.host.as_str(), pin.port), ("127.0.0.1", port));
    assert_eq!(pin.kind, PinKind::Certificate);
    assert_eq!(pin.sha256, digest);
}

/// An HTTP proxy on loopback that notes the ports it is asked to reach and
/// relays to them. It ends with the test process.
struct Relay {
    port: u16,
    asked: Arc<Mutex<Vec<u16>>>,
}

impl Relay {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let noted = Arc::clone(&asked);
        thread::spawn(move || {
            while let Ok((client, _)) = listener.accept() {
                let noted = Arc::clone(&noted);
                thread::spawn(move || relay(client, &noted));
            }
        });
        Self { port, asked }
    }

    /// How often it was asked to reach `port`.
    fn asked(&self, port: u16) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|asked| **asked == port).count()
    }
}

/// Answers one `CONNECT`; gives up on anything that fails.
fn relay(mut client: TcpStream, noted: &Mutex<Vec<u16>>) -> Option<()> {
    let mut request = Vec::new();
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") {
        client.read_exact(&mut byte).ok()?;
        request.extend(byte);
    }
    let target = str::from_utf8(&request).ok()?.split_whitespace().nth(1)?;
    noted
        .lock()
        .unwrap()
        .push(target.rsplit_once(':')?.1.parse().ok()?);
    let mut server = TcpStream::connect(target).ok()?;
    client
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .ok()?;
    let (mut from_client, mut to_server) = (client.try_clone().ok()?, server.try_clone().ok()?);
    thread::spawn(move || {
        drop(io::copy(&mut from_client, &mut to_server));
        to_server.shutdown(Shutdown::Write)
    });
    io::copy(&mut server, &mut client).ok()?;
    client.shutdown(Shutdown::Write).ok()
}

/// Stores Ada's account, which sends through `outgoing` on loopback and has
/// `relay` as its own proxy.
fn store_proxied_account(dir: &Path, outgoing: u16, relay: u16) {
    let mut storage = storage(dir);
    let ada = account(&mut storage);
    let loopback = |port| Endpoint {
        host: "127.0.0.1".to_owned(),
        port,
        security: Security::Tls,
    };
    let settings = ServerSettings::Imap(ImapSettings {
        // Nothing listens there.
        incoming: loopback(1),
        outgoing: loopback(outgoing),
        username: ADA.to_owned(),
        auth: Auth::Password,
        sieve: None,
    });
    storage.set_account_settings(ada, &settings).unwrap();
    let own = ProxyRoute::Proxy(Proxy {
        kind: ProxyKind::HttpConnect,
        host: "127.0.0.1".to_owned(),
        port: relay,
        username: None,
    });
    storage.set_account_proxy(ada, Some(&own)).unwrap();
}

/// A new account has no proxy of its own yet, so the certificate it was
/// refused is not looked for through that of another one on the same server.
#[test]
fn a_new_accounts_certificate_is_not_looked_up_through_another_accounts_proxy() {
    let dir = tempdir().unwrap();
    let server = SelfSigned::start(&KeyPair::generate().unwrap());
    let relay = Relay::start();
    store_proxied_account(dir.path(), server.port, relay.port);
    let mut app = start(Os::MacOs, Idiom::Desktop, dir.path());
    app.wait_for("label:Search mail").unwrap();
    app.press("role:tab[Settings] >> nth=0").unwrap();
    app.press("role:tab[Accounts]").unwrap();
    app.wait_for("role:button[Add account] >> nth=0").unwrap();
    app.press("role:button[Add account] >> nth=0").unwrap();
    app.wait_for("role:button[Other email]").unwrap();
    app.press("role:button[Other email]").unwrap();
    app.type_text("label:Email address", "grace@example.com")
        .unwrap();
    app.press("role:button[Continue]").unwrap();
    app.wait_for("No server settings were found. Fill in the details below.")
        .unwrap();
    app.type_text("label:Password", "secret").unwrap();
    app.clear("label:Incoming port").unwrap();
    app.type_text("label:Incoming port", &server.port.to_string())
        .unwrap();
    app.type_text("label:Outgoing host", "127.0.0.1").unwrap();
    app.type_text("label:Incoming host", "127.0.0.1").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("role:button[Check certificate]").unwrap();
    app.press("role:button[Check certificate]").unwrap();
    app.wait_for(&shown(&sha256(&server.der))).unwrap();
    assert_eq!(relay.asked(server.port), 0);
}

#[test]
fn an_accounts_certificates_are_looked_up_through_its_own_proxy() {
    let dir = tempdir().unwrap();
    let incoming = SelfSigned::start(&KeyPair::generate().unwrap());
    let outgoing = SelfSigned::start(&KeyPair::generate().unwrap());
    let relay = Relay::start();
    store_proxied_account(dir.path(), outgoing.port, relay.port);
    let mut app = start(Os::MacOs, Idiom::Desktop, dir.path());
    app.wait_for("label:Search mail").unwrap();
    app.press("role:tab[Settings] >> nth=0").unwrap();

    // From the settings nothing names the account: its server does.
    app.press("role:tab[Network]").unwrap();
    app.wait_for("role:button[Check a server…]").unwrap();
    app.press("role:button[Check a server…]").unwrap();
    app.press(&format!("127.0.0.1:{}", outgoing.port)).unwrap();
    app.wait_for(&shown(&sha256(&outgoing.der))).unwrap();
    assert_eq!(relay.asked(outgoing.port), 1);
    app.press_key("escape").unwrap();
    app.wait_for_gone(TRUST, GONE).unwrap();

    // A refused save names the account: the new server is not yet its own.
    app.press("role:tab[Accounts]").unwrap();
    app.wait_for("role:button[Server settings]").unwrap();
    app.press("role:button[Server settings]").unwrap();
    app.wait_for("label:Incoming host").unwrap();
    app.clear("label:Incoming port").unwrap();
    app.type_text("label:Incoming port", &incoming.port.to_string())
        .unwrap();
    app.type_text("label:Password", "secret").unwrap();
    // Return saves: a notice of the failing sync lies over the button.
    app.press_key("enter").unwrap();
    app.wait_for("role:button[Check certificate]").unwrap();
    let saving = relay.asked(incoming.port);
    app.press("role:button[Check certificate]").unwrap();
    app.wait_for(&shown(&sha256(&incoming.der))).unwrap();
    assert_eq!(relay.asked(incoming.port), saving + 1);
}

#[test]
fn a_server_is_checked_trusted_and_distrusted_from_the_settings() {
    let dir = tempdir().unwrap();
    let SelfSigned { port, der, .. } = SelfSigned::start(&KeyPair::generate().unwrap());
    let name = format!("127.0.0.1:{port}");
    let mut app = desktop(dir.path());
    app.wait_for("Nothing added").unwrap();
    app.press("role:button[Check a server…]").unwrap();
    app.press("role:button[Get certificate]").unwrap();
    app.wait_for("Enter the server’s host.").unwrap();

    // A port nobody listens on fails, and can be tried again.
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed = free.local_addr().unwrap().port();
    drop(free);
    app.type_text("label:Server host", "127.0.0.1").unwrap();
    app.clear("label:Server port").unwrap();
    app.type_text("label:Server port", &closed.to_string())
        .unwrap();
    app.press("role:button[Get certificate]").unwrap();
    app.wait_for("Couldn’t get the certificate").unwrap();
    app.wait_for("role:button[Try again]").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("Couldn’t get the certificate", GONE)
        .unwrap();

    app.press("role:button[Check a server…]").unwrap();
    app.type_text("label:Server host", "127.0.0.1").unwrap();
    app.clear("label:Server port").unwrap();
    app.type_text("label:Server port", &port.to_string())
        .unwrap();
    app.press("role:button[Get certificate]").unwrap();
    app.wait_for(COMPARED).unwrap();
    app.press(COMPARED).unwrap();
    app.press(TRUST).unwrap();
    app.wait_for_gone(TRUST, GONE).unwrap();
    app.wait_for(&shown(&sha256(&der))).unwrap();
    app.wait_for(&name).unwrap();

    app.press(&format!("role:button[View certificate of {name}]"))
        .unwrap();
    app.wait_for("You already trust this certificate for this server.")
        .unwrap();
    app.press_key("escape").unwrap();

    let remove = format!("role:button[Stop trusting {name}]");
    answer(&mut app, "Cancel");
    app.press(&remove).unwrap();
    app.wait_for(&name).unwrap();
    answer(&mut app, "Stop trusting");
    app.press(&remove).unwrap();
    app.wait_for("Nothing added").unwrap();
    assert!(storage(dir.path()).network().unwrap().pins.is_empty());
}

#[test]
fn a_trusted_key_outlives_a_renewal_and_each_pin_goes_by_itself() {
    let dir = tempdir().unwrap();
    let key = KeyPair::generate().unwrap();
    let mut server = SelfSigned::start(&key);
    let port = server.port;
    let key_digest = fluxmail_net::hex(&fluxmail_net::spki_sha256(&server.der).unwrap());
    let view = format!("role:button[View certificate of 127.0.0.1:{port}]");
    let trust_key = "role:button[Trust this key]";
    let pins = || storage(dir.path()).network().unwrap().pins;
    let mut app = desktop(dir.path());

    app.press("role:button[Check a server…]").unwrap();
    app.type_text("label:Server host", "127.0.0.1").unwrap();
    app.clear("label:Server port").unwrap();
    app.type_text("label:Server port", &port.to_string())
        .unwrap();
    app.press("role:button[Get certificate]").unwrap();
    app.wait_for(TRUST).unwrap();
    app.press("role:radio[The server’s key]").unwrap();
    app.wait_for(&shown(&key_digest)).unwrap();
    app.wait_for("text:/^Renewed certificates keep working/")
        .unwrap();
    assert!(!app.screen().enabled(trust_key).unwrap());
    app.press(COMPARED).unwrap();
    app.press(trust_key).unwrap();
    app.wait_for_gone(trust_key, GONE).unwrap();
    app.wait_for(&view).unwrap();
    let held = pins();
    let [pin] = held.as_slice() else {
        panic!("expected one pin, got {held:?}");
    };
    assert_eq!(
        (pin.kind, pin.sha256.as_str()),
        (PinKind::PublicKey, key_digest.as_str())
    );

    // A new certificate of the same key is trusted; adding it by itself
    // needs no second comparison.
    server.renew(&key);
    let renewed = sha256(&server.der);
    app.press(&view).unwrap();
    app.wait_for("text:/^You already trust this server’s key/")
        .unwrap();
    app.press(TRUST).unwrap();
    app.wait_for_gone(TRUST, GONE).unwrap();
    app.wait_for(&shown(&renewed)).unwrap();
    assert_eq!(pins().len(), 2);

    // The key goes by itself, after asking; the certificate stays.
    let start: String = key_digest.chars().take(8).collect();
    let remove = format!("role:button[Stop trusting the fingerprint starting with {start}]");
    answer(&mut app, "Cancel");
    app.press(&remove).unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    assert_eq!(pins().len(), 2);
    answer(&mut app, "Stop trusting");
    app.press(&remove).unwrap();
    app.wait_for_gone(&shown(&key_digest), GONE).unwrap();
    let held = pins();
    let [pin] = held.as_slice() else {
        panic!("expected one pin, got {held:?}");
    };
    assert_eq!(
        (pin.kind, pin.sha256.as_str()),
        (PinKind::Certificate, renewed.as_str())
    );

    // Another key is not what was trusted.
    server.renew(&KeyPair::generate().unwrap());
    app.press(&view).unwrap();
    app.wait_for("text:/^This doesn’t match what you trusted/")
        .unwrap();
    assert!(!app.screen().enabled(TRUST).unwrap());
}

#[test]
fn an_authority_from_a_file_is_shown_before_it_is_trusted() {
    let dir = tempdir().unwrap();
    let files = tempdir().unwrap();
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(DnType::CommonName, "Example Works CA");
    let authority = params.self_signed(&KeyPair::generate().unwrap()).unwrap();
    // The bare DER, as a `.cer` often is.
    let good = files.path().join("works.cer");
    std::fs::write(&good, authority.der()).unwrap();
    let bad = files.path().join("notes.pem");
    std::fs::write(&bad, "nothing here").unwrap();
    let digest = sha256(authority.der());
    let mut app = desktop(dir.path());
    let add = "role:button[Add authority from file…]";
    let trust = "role:button[Trust this authority]";

    app.on_open_dialog(vec![bad]).unwrap();
    app.press(add).unwrap();
    app.wait_for("This file has no certificate authority FluxMail can use.")
        .unwrap();

    app.on_open_dialog(vec![good]).unwrap();
    app.press(add).unwrap();
    app.wait_for(&shown(&digest)).unwrap();
    assert!(!app.screen().enabled(trust).unwrap());
    assert!(
        storage(dir.path())
            .network()
            .unwrap()
            .authorities
            .is_empty()
    );
    app.press(COMPARED).unwrap();
    app.press(trust).unwrap();
    app.wait_for_gone(trust, GONE).unwrap();

    let remove = "role:button[Stop trusting Example Works CA]";
    app.wait_for(remove).unwrap();
    answer(&mut app, "Stop trusting");
    app.press(remove).unwrap();
    app.wait_for("Nothing added").unwrap();
}

#[test]
fn a_change_the_server_refuses_is_explained_and_given_up_after_asking() {
    let dir = tempdir().unwrap();
    {
        let mut storage = storage(dir.path());
        let ada = account(&mut storage);
        let mut queue = |name: &str| {
            let payload =
                format!(r#"{{"op":"create_mailbox","mailbox":1,"parent":null,"name":"{name}"}}"#);
            storage
                .enqueue_op(ada, OpKind::CreateMailbox, payload.into_bytes(), 0)
                .unwrap()
                .id
        };
        let refused = queue("Projects");
        queue("Later");
        assert!(storage.fail_op(refused, "quota exceeded").unwrap());
    }
    let mut app = start(Os::Android, Idiom::Phone, dir.path());
    app.wait_for("label:Search mail").unwrap();
    app.press("role:button[More mailbox actions]").unwrap();
    app.press("role:menuitem[Outbox…]").unwrap();
    app.wait_for("Waiting for the server").unwrap();
    app.wait_for("text:/quota exceeded/").unwrap();
    app.wait_for("Will be sent when the server is reachable.")
        .unwrap();
    // Only the change that failed can be given up.
    let give_up = "role:button[Give up: Create folder]";
    assert_eq!(app.screen().count(give_up).unwrap(), 1);

    let asked = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&asked);
    app.on_dialog(move |dialog| {
        *seen.lock().unwrap() = dialog.message.clone();
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press(give_up).unwrap();
    assert!(
        asked
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|text| text.starts_with("The folder goes back"))
    );
    app.wait_for("text:/quota exceeded/").unwrap();

    answer(&mut app, "Give up");
    app.press(give_up).unwrap();
    app.wait_for_gone("text:/quota exceeded/", GONE).unwrap();
    app.wait_for("Will be sent when the server is reachable.")
        .unwrap();
}
