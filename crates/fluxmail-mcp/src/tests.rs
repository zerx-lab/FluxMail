//! The tools as an MCP client calls them, over a real engine whose mail
//! servers are scripted.

use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use clap::Parser;
use fluxmail_engine::{
    AuthError, AuthErrorKind, Authorizer, Credential, Discovery, DiscoveryError, Engine,
    EngineOptions, Envelope, Grant, Interrupt, Login, PendingGrant, PopConnector, PopEntry,
    PopFeatures, PopSession, Refreshed, RemoteError, RemoteErrorKind, Services, Submission,
    SubmissionFeatures, Submitter, TokenPurpose,
};
use fluxmail_host::Keychain;
use fluxmail_proto::{
    Auth, Command, EmailAddress, Endpoint, Failure, NewAccount, OAuthProvider, Pop3Retention,
    Pop3Settings, Query, Response, Security, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use rmcp::{RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    Cli,
    accounts::{self, Person, Wanted},
    daemon::{self, Service},
    ipc::{self, Client},
    server::{MailServer, Options, UNHEARD},
};

const INVOICE: &str = "From: Grace <grace@example.org>\r\n\
    To: Ada <ada@example.org>\r\n\
    Subject: Invoice 42\r\n\
    Date: Tue, 01 Dec 2026 10:00:00 +0000\r\n\
    Message-ID: <invoice@example.org>\r\n\
    MIME-Version: 1.0\r\n\
    Content-Type: multipart/mixed; boundary=b\r\n\r\n\
    --b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nPlease pay the zeppelin.\r\n\
    --b\r\nContent-Type: text/csv; charset=utf-8\r\n\
    Content-Disposition: attachment; filename=\"rows.csv\"\r\n\r\na,b\r\n\
    --b\r\nContent-Type: application/pdf\r\n\
    Content-Disposition: attachment; filename=\"../../evil.pdf\"\r\n\r\n%PDF\r\n\
    --b--\r\n";
const LUNCH: &str = "From: Alan <alan@example.org>\r\n\
    To: Ada <ada@example.org>\r\n\
    Subject: Lunch\r\n\
    Date: Wed, 02 Dec 2026 10:00:00 +0000\r\n\
    Message-ID: <lunch@example.org>\r\n\r\n\
    Tomorrow at noon?\r\n";

struct Maildrop;

impl PopConnector for Maildrop {
    fn connect(&self, _: &Endpoint, login: &Login<'_>) -> Result<Box<dyn PopSession>, RemoteError> {
        if !matches!(login.credential, Credential::Password("secret")) {
            return Err(RemoteError::new(RemoteErrorKind::Rejected, "bad password"));
        }
        Ok(Box::new(Maildrop))
    }
}

impl PopSession for Maildrop {
    fn features(&self) -> PopFeatures {
        PopFeatures::default()
    }

    fn list(&mut self) -> Result<Vec<PopEntry>, RemoteError> {
        Ok([INVOICE, LUNCH]
            .iter()
            .zip(1..)
            .map(|(raw, number)| PopEntry {
                number,
                uid: format!("uid-{number}"),
                size: u32::try_from(raw.len()).unwrap(),
            })
            .collect())
    }

    fn headers(&mut self, _: &[u32]) -> Result<Vec<(u32, Vec<u8>)>, RemoteError> {
        Err(RemoteError::new(RemoteErrorKind::Protocol, "no TOP"))
    }

    fn retrieve(&mut self, number: u32) -> Result<Vec<u8>, RemoteError> {
        Ok(if number == 1 { INVOICE } else { LUNCH }.into())
    }

    fn delete(&mut self, _: &[u32]) -> Result<(), RemoteError> {
        Ok(())
    }

    fn quit(&mut self) -> Result<(), RemoteError> {
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        None
    }
}

/// An SMTP server that keeps what it is given, and refuses mail to
/// `nobody@example.org` for good. The connection breaks while it takes mail
/// to `lost@example.org`.
#[derive(Clone, Default)]
struct Relay {
    taken: Arc<Mutex<Vec<(Envelope, String)>>>,
    down: Arc<AtomicBool>,
    /// How many recipients it takes in one transaction.
    at_once: Arc<Mutex<Option<u32>>>,
}

impl Submitter for Relay {
    fn connect(&self, _: &Endpoint, _: &Login<'_>) -> Result<Box<dyn Submission>, RemoteError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(RemoteError::new(RemoteErrorKind::Unreachable, "no route"));
        }
        Ok(Box::new(self.clone()))
    }
}

impl Submission for Relay {
    fn features(&self) -> SubmissionFeatures {
        SubmissionFeatures {
            max_recipients: *self.at_once.lock().unwrap(),
            ..SubmissionFeatures::default()
        }
    }

    fn send(&mut self, envelope: &Envelope, message: &[u8]) -> Result<(), RemoteError> {
        if envelope
            .recipients
            .iter()
            .any(|to| to == "nobody@example.org")
        {
            return Err(RemoteError::new(RemoteErrorKind::Protocol, "no such user"));
        }
        if envelope
            .recipients
            .iter()
            .any(|to| to == "lost@example.org")
        {
            return Err(RemoteError::new(RemoteErrorKind::Unreachable, "reset"));
        }
        self.taken
            .lock()
            .unwrap()
            .push((envelope.clone(), String::from_utf8_lossy(message).into()));
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        None
    }

    fn quit(&mut self) {}
}

/// Discovery that finds nothing, and only once the test lets go of it.
struct SlowDiscovery(Mutex<mpsc::Receiver<()>>);

impl Discovery for SlowDiscovery {
    fn discover(&self, _: &EmailAddress) -> Result<Vec<ServerSettings>, DiscoveryError> {
        // An error is the sender being dropped, which is the signal.
        self.0.lock().unwrap().recv().unwrap_err();
        Ok(Vec::new())
    }
}

/// A provider whose page nobody ever finishes; each sign-in has its own.
#[derive(Default)]
struct Unattended(AtomicU32);

impl Authorizer for Unattended {
    fn begin(
        &self,
        _: &OAuthProvider,
        _: TokenPurpose,
        _: Option<&str>,
    ) -> Result<Box<dyn PendingGrant>, AuthError> {
        let number = self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(OpenPage {
            url: format!("https://provider.example/{number}"),
            closed: Arc::default(),
        }))
    }

    fn refresh(&self, _: &OAuthProvider, _: TokenPurpose, _: &str) -> Result<Refreshed, AuthError> {
        Err(AuthError::new(AuthErrorKind::Denied, "nobody signed in"))
    }

    fn revoke(&self, _: &OAuthProvider, _: &str) -> Result<(), AuthError> {
        Ok(())
    }
}

struct OpenPage {
    url: String,
    closed: Arc<Closed>,
}

#[derive(Default)]
struct Closed(Mutex<bool>, Condvar);

impl Interrupt for Closed {
    fn interrupt(&self) {
        *self.0.lock().unwrap() = true;
        self.1.notify_all();
    }
}

impl PendingGrant for OpenPage {
    fn url(&self) -> &str {
        &self.url
    }

    fn wait(&mut self, timeout: Duration) -> Result<Grant, AuthError> {
        let closed = self.closed.0.lock().unwrap();
        let (closed, _) = self
            .closed
            .1
            .wait_timeout_while(closed, timeout, |closed| !*closed)
            .unwrap();
        Err(if *closed {
            AuthError::new(AuthErrorKind::Denied, "canceled")
        } else {
            AuthError::new(AuthErrorKind::TimedOut, "nobody signed in")
        })
    }

    fn complete(&mut self, _: &str) -> Result<Grant, AuthError> {
        Err(AuthError::new(AuthErrorKind::Invalid, "not an answer"))
    }

    fn is_open(&self) -> bool {
        !*self.closed.0.lock().unwrap()
    }

    fn interrupter(&self) -> Arc<dyn Interrupt> {
        Arc::<Closed>::clone(&self.closed)
    }
}

struct Rig {
    data: TempDir,
    files: TempDir,
    relay: Relay,
    service: Arc<Service>,
}

impl Rig {
    fn start() -> Self {
        Self::start_with(|_| {})
    }

    fn start_with(change: impl FnOnce(&mut Services)) -> Self {
        let relay = Relay::default();
        let mut services = fluxmail_host::services(
            Box::new(SqliteStorage::open_in_memory().unwrap()),
            Box::new(Keychain::memory()),
            // Known providers are found without the network.
            true,
            None,
        );
        services.pop3 = Box::new(Maildrop);
        services.submitter = Box::new(relay.clone());
        change(&mut services);
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::new(services, EngineOptions::default());
        let service = daemon::serve(data.path(), engine).unwrap();
        Self {
            data,
            files: tempfile::tempdir().unwrap(),
            relay,
            service,
        }
    }

    fn client(&self) -> Client {
        Client::attached(self.data.path().to_owned())
    }

    fn legacy_events(&self) -> std::io::BufReader<TcpStream> {
        // Before individual events the greeting carried just a version and token.
        let path = self.data.path().join("endpoint.json");
        let endpoint: ipc::Endpoint = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let mut stream =
            TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, endpoint.port)).unwrap();
        stream
            .set_read_timeout(Some(ipc::GREETING_TIMEOUT))
            .unwrap();
        let hello = json!({"version": ipc::VERSION, "token": endpoint.token});
        ipc::write_line(&mut stream, &hello).unwrap();
        let mut old = std::io::BufReader::new(stream);
        assert!(matches!(
            ipc::read_line(&mut old).unwrap(),
            ipc::Greeting::Ready
        ));
        ipc::write_line(old.get_mut(), &ipc::Call::Events).unwrap();
        assert!(matches!(
            ipc::read_line(&mut old).unwrap(),
            ipc::Reply::Done
        ));
        old
    }

    /// Adds an account over the socket, as the command line does.
    fn with_account(self, address: &str) -> Self {
        let client = self.client();
        client
            .execute(Command::AddAccount(NewAccount {
                display_name: "Ada".to_owned(),
                address: EmailAddress::parse(address).unwrap(),
            }))
            .unwrap();
        let Response::Accounts(accounts) = client.query(Query::Accounts).unwrap() else {
            panic!("no accounts");
        };
        let endpoint = |port| Endpoint {
            host: "mail.example.org".to_owned(),
            port,
            security: Security::Tls,
        };
        client
            .execute(Command::ConfigureAccount {
                id: accounts.last().unwrap().id,
                settings: ServerSettings::Pop3(Pop3Settings {
                    incoming: endpoint(995),
                    outgoing: endpoint(465),
                    username: address.to_owned(),
                    auth: Auth::Password,
                    retention: Pop3Retention::Keep,
                    sieve: None,
                }),
                secret: Some("secret".to_owned()),
            })
            .unwrap();
        self
    }

    async fn session(&self, files: bool, read_only: bool) -> Session {
        let files = files.then(|| self.files.path().canonicalize().unwrap());
        self.serve(Options {
            files,
            read_only,
            browse: Arc::new(|_| {}),
            patience: Duration::from_secs(20),
            unheard: UNHEARD,
        })
        .await
    }

    /// A session whose browser hands over the addresses it is sent to.
    async fn browsing(&self, patience: Duration) -> (Session, mpsc::Receiver<String>) {
        self.browsing_for(patience, UNHEARD).await
    }

    async fn browsing_for(
        &self,
        patience: Duration,
        unheard: Duration,
    ) -> (Session, mpsc::Receiver<String>) {
        let (visit, visits) = mpsc::channel();
        let options = Options {
            files: None,
            read_only: false,
            browse: Arc::new(move |url| visit.send(url.to_owned()).unwrap()),
            patience,
            unheard,
        };
        (self.serve(options).await, visits)
    }

    async fn serve(&self, options: Options) -> Session {
        let server = MailServer::new(self.client(), options);
        let (near, far) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move { server.serve(far).await.unwrap().waiting().await });
        Session(().serve(near).await.unwrap())
    }
}

/// One MCP client, with its own server.
struct Session(RunningService<RoleClient, ()>);

impl Session {
    async fn tools(&self) -> HashSet<String> {
        let tools = self.0.list_all_tools().await.unwrap();
        tools.into_iter().map(|tool| tool.name.into()).collect()
    }

    /// The text a tool answered; its error text as `Err`.
    async fn call(&self, tool: &'static str, args: Value) -> Result<String, String> {
        let params =
            CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone());
        let result = self.0.call_tool(params).await.unwrap();
        let text = result
            .content
            .iter()
            .filter_map(|block| block.as_text().map(|text| text.text.as_str()))
            .collect();
        if result.is_error == Some(true) {
            Err(text)
        } else {
            Ok(text)
        }
    }

    async fn json(&self, tool: &'static str, args: Value) -> Value {
        serde_json::from_str(&self.call(tool, args).await.unwrap()).unwrap()
    }

    /// The only message a search finds.
    async fn found(&self, args: Value) -> Value {
        let page = self.json("search_messages", args).await;
        let messages = page["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "{page}");
        messages[0].clone()
    }
}

/// Someone at a terminal who types what the closure says.
struct Typist<F>(F);

impl<F: FnMut() -> &'static str> Person for Typist<F> {
    fn browse(&mut self, _: &str) -> Result<(), Failure> {
        Err(ipc::unavailable("there is no browser"))
    }

    fn enter_code(&mut self, _: &str, _: &str) -> Result<(), Failure> {
        Err(ipc::unavailable("there is no other device"))
    }

    fn secret(&mut self, _: &Wanted<'_>) -> Result<String, Failure> {
        Ok((self.0)().to_owned())
    }
}

/// Sends a request as a browser does, and reads the whole answer.
async fn visit(url: &str, secret: Option<&'static str>) -> String {
    let (host, path) = url
        .strip_prefix("http://")
        .unwrap()
        .split_once('/')
        .unwrap();
    let (host, path) = (host.to_owned(), path.to_owned());
    tokio::task::spawn_blocking(move || {
        let mut stream = TcpStream::connect(host).unwrap();
        let (method, body) = match secret {
            Some(secret) => ("POST", format!("secret={secret}")),
            None => ("GET", String::new()),
        };
        write!(
            stream,
            "{method} /{path} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    })
    .await
    .unwrap()
}

async fn next_visit(visits: mpsc::Receiver<String>) -> (String, mpsc::Receiver<String>) {
    tokio::task::spawn_blocking(move || {
        let url = visits.recv_timeout(Duration::from_secs(10)).unwrap();
        (url, visits)
    })
    .await
    .unwrap()
}

fn setup_of(name: &str) -> Value {
    json!({
        "address": "ada@example.org",
        "name": name,
        "pop3": "mail.example.org",
        "smtp": "mail.example.org",
    })
}

#[test]
fn an_agent_sets_an_account_up_and_the_password_goes_through_the_page() {
    run(async {
        let rig = Rig::start();
        let (session, visits) = rig.browsing(Duration::from_secs(20)).await;
        let person = async {
            let (url, _) = next_visit(visits).await;
            let elsewhere = url.rsplit_once('/').unwrap().0.to_owned() + "/";
            assert!(visit(&elsewhere, None).await.starts_with("HTTP/1.1 404"));
            let form = visit(&url, None).await;
            assert!(form.contains("ada@example.org"), "{form}");
            // The agent chose the servers: the person is told.
            assert!(form.contains("mail.example.org") && form.contains("The AI named"));
            assert!(!form.contains("refused"));
            let again = visit(&url, Some("wrong")).await;
            assert!(again.contains("bad password"), "{again}");
            let done = visit(&url, Some("+secret%0A")).await;
            assert!(done.contains("is signed in"), "{done}");
        };
        let (answer, ()) = tokio::join!(session.call("add_account", setup_of("Ada")), person);
        assert!(answer.unwrap().starts_with("Added ada@example.org"));
        let accounts = session.json("list_accounts", json!({})).await;
        assert_eq!(accounts[0]["name"], "Ada");
        let id = &accounts[0]["id"];
        session
            .call("remove_account", json!({"account_id": id}))
            .await
            .unwrap();
        let none = session.call("list_accounts", json!({})).await;
        assert!(none.unwrap_err().contains("add_account"));
    });
}

#[test]
fn a_slow_person_is_waited_for_and_a_changed_request_starts_over() {
    run(async {
        let rig = Rig::start();
        let (session, visits) = rig.browsing(Duration::from_millis(300)).await;
        let first = session.json("add_account", setup_of("Ada")).await;
        assert_eq!(first["status"], "waiting_for_user");
        let (url, visits) = next_visit(visits).await;
        assert_eq!(first["url"], url.as_str());
        // The same request joins the setup that runs.
        let same = session.json("add_account", setup_of("Ada")).await;
        assert_eq!(same["url"], url.as_str());
        visits.try_recv().unwrap_err();

        let other = session.json("add_account", setup_of("Grace")).await;
        let (new, visits) = next_visit(visits).await;
        assert_eq!(other["url"], new.as_str());
        assert_ne!(new, url);
        // It ends between two calls: the next one still hears of it.
        assert!(visit(&new, Some("secret")).await.contains("is signed in"));
        let done = session.call("add_account", setup_of("Grace")).await;
        assert!(done.unwrap().starts_with("Added"));
        let accounts = session.json("list_accounts", json!({})).await;
        assert_eq!(accounts.as_array().unwrap().len(), 1);
        assert_eq!(accounts[0]["name"], "Grace");

        let id = &accounts[0]["id"];
        let again = session
            .json("sign_in_account", json!({"account_id": id}))
            .await;
        assert_eq!(again["status"], "waiting_for_user");
        next_visit(visits).await;
    });
}

#[test]
fn an_outcome_nobody_heard_does_not_answer_a_later_request() {
    run(async {
        let rig = Rig::start();
        let patience = Duration::from_millis(300);
        let (session, visits) = rig.browsing(patience).await;
        session.json("add_account", setup_of("Ada")).await;
        let (url, visits) = next_visit(visits).await;
        assert!(visit(&url, Some("secret")).await.contains("is signed in"));
        // The agent never asks how it ended, and removes the account.
        let accounts = session.json("list_accounts", json!({})).await;
        let id = json!({"account_id": accounts[0]["id"]});
        session.call("remove_account", id).await.unwrap();
        let again = session.json("add_account", setup_of("Ada")).await;
        assert_eq!(again["status"], "waiting_for_user", "{again}");
        let (new, _visits) = next_visit(visits).await;
        assert_ne!(new, url);

        // The account that is being set up can be removed too, once.
        let accounts = session.json("list_accounts", json!({})).await;
        let id = json!({"account_id": accounts[0]["id"]});
        session.call("remove_account", id.clone()).await.unwrap();
        session.call("list_accounts", json!({})).await.unwrap_err();
        session.call("remove_account", id).await.unwrap_err();

        // Access expired again long after the last sign-in.
        let rig = Rig::start().with_account("ada@example.org");
        let (session, visits) = rig.browsing_for(patience, Duration::ZERO).await;
        let accounts = session.json("list_accounts", json!({})).await;
        let id = json!({"account_id": accounts[0]["id"]});
        session.json("sign_in_account", id.clone()).await;
        let (url, visits) = next_visit(visits).await;
        assert!(visit(&url, Some("secret")).await.contains("is signed in"));
        // The page is answered just before the outcome is kept.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let again = session.json("sign_in_account", id).await;
        assert_eq!(again["status"], "waiting_for_user", "{again}");
        assert_ne!(next_visit(visits).await.0, url);
    });
}

#[test]
fn an_abandoned_provider_page_keeps_nobody_from_removing_or_starting_over() {
    run(async {
        let rig = Rig::start_with(|services| {
            services.authorizer = Box::new(Unattended::default());
        });
        let (session, visits) = rig.browsing(Duration::from_millis(300)).await;
        let setup = |name: &str| json!({"address": "ada@gmail.com", "name": name});
        session.json("add_account", setup("Ada")).await;
        let (first, visits) = next_visit(visits).await;
        let accounts = session.json("list_accounts", json!({})).await;
        let id = json!({"account_id": accounts[0]["id"]});
        session.call("remove_account", id).await.unwrap();
        session.call("list_accounts", json!({})).await.unwrap_err();

        let again = session.json("add_account", setup("Ada")).await;
        assert_eq!(again["status"], "waiting_for_user", "{again}");
        let (second, visits) = next_visit(visits).await;
        assert_ne!(second, first);

        // Another request takes the place of the one that waits.
        let other = session.json("add_account", setup("Grace")).await;
        assert_eq!(other["status"], "waiting_for_user", "{other}");
        assert_ne!(next_visit(visits).await.0, second);
        let accounts = session.json("list_accounts", json!({})).await;
        assert_eq!(accounts.as_array().unwrap().len(), 1);
        assert_eq!(accounts[0]["name"], "Grace");
    });
}

#[test]
fn an_added_account_is_reported_however_late_the_agent_asks() {
    run(async {
        let rig = Rig::start();
        let patience = Duration::from_millis(300);
        let (session, visits) = rig.browsing_for(patience, Duration::ZERO).await;
        session.json("add_account", setup_of("Ada")).await;
        let (url, visits) = next_visit(visits).await;
        assert!(visit(&url, Some("secret")).await.contains("is signed in"));
        // The page is answered just before the outcome is kept.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let done = session.call("add_account", setup_of("Ada")).await;
        assert!(done.unwrap().starts_with("Added ada@example.org"));

        // Not when another session has removed the account by then.
        let accounts = session.json("list_accounts", json!({})).await;
        let id = json!({"account_id": accounts[0]["id"]});
        session.call("remove_account", id).await.unwrap();
        session.json("add_account", setup_of("Ada")).await;
        let (url, visits) = next_visit(visits).await;
        assert!(visit(&url, Some("secret")).await.contains("is signed in"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (elsewhere, _visits) = rig.browsing(patience).await;
        let accounts = elsewhere.json("list_accounts", json!({})).await;
        let id = json!({"account_id": accounts[0]["id"]});
        elsewhere.call("remove_account", id).await.unwrap();
        let again = session.json("add_account", setup_of("Ada")).await;
        assert_eq!(again["status"], "waiting_for_user", "{again}");
        assert_ne!(next_visit(visits).await.0, url);
    });
}

#[test]
fn no_page_is_announced_while_the_servers_are_looked_up() {
    run(async {
        let (release, held) = mpsc::channel();
        let rig = Rig::start_with(|services| {
            services.discovery = Box::new(SlowDiscovery(Mutex::new(held)));
        });
        let (session, visits) = rig.browsing(Duration::from_millis(300)).await;
        let address = json!({"address": "ada@example.org"});
        let waiting = session.json("add_account", address.clone()).await;
        assert_eq!(waiting["status"], "waiting_for_user");
        assert_eq!(waiting["url"], Value::Null);
        let note = waiting["note"].as_str().unwrap();
        assert!(note.contains("no page is open yet"), "{note}");
        visits.try_recv().unwrap_err();

        drop(release);
        let ended = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let answer = session.call("add_account", address.clone()).await;
                if answer.is_err() {
                    break answer;
                }
            }
        })
        .await
        .unwrap();
        assert!(ended.unwrap_err().contains("no servers are known"));
    });
}

#[test]
fn a_setup_with_half_the_servers_is_refused() {
    run(async {
        let rig = Rig::start();
        let session = rig.session(false, false).await;
        for extra in [
            json!({"imap": "a"}),
            json!({"smtp": "a"}),
            json!({"imap": "a", "pop3": "b", "smtp": "c"}),
            json!({"username": "ada"}),
        ] {
            let mut args = json!({"address": "ada@example.org"});
            let fields = extra.as_object().unwrap().clone();
            args.as_object_mut().unwrap().extend(fields);
            session.call("add_account", args).await.unwrap_err();
        }
    });
}

fn account_command(args: &[&str]) -> accounts::Command {
    let line = ["fluxmail-mcp", "account"].iter().chain(args);
    match Cli::try_parse_from(line).unwrap().command {
        crate::Command::Account(command) => command,
        _ => panic!("not an account command"),
    }
}

#[test]
fn a_mistyped_password_is_asked_for_again_before_the_setup_is_undone() {
    let rig = Rig::start();
    let client = rig.client();
    let known = || match client.query(Query::Accounts).unwrap() {
        Response::Accounts(accounts) => accounts.len(),
        _ => panic!("no accounts"),
    };
    let add = || {
        let host = "mail.example.org";
        account_command(&["add", "ada@example.org", "--pop3", host, "--smtp", host])
    };
    let mut asked = 0;
    let refused = accounts::run(
        &client,
        add(),
        &mut Typist(|| {
            asked += 1;
            "wrong"
        }),
    );
    assert!(refused.unwrap_err().to_string().contains("bad password"));
    assert_eq!((asked, known()), (3, 0));

    let mut answers = ["wrong", "secret"].into_iter();
    accounts::run(&client, add(), &mut Typist(|| answers.next().unwrap())).unwrap();
    assert_eq!(known(), 1);
}

/// Someone who leaves the page open while another session, which types the
/// right password, sets the same account up.
struct Abandoning<'a>(&'a Rig);

impl Person for Abandoning<'_> {
    fn browse(&mut self, _: &str) -> Result<(), Failure> {
        Err(ipc::unavailable("there is no browser"))
    }

    fn enter_code(&mut self, _: &str, _: &str) -> Result<(), Failure> {
        Err(ipc::unavailable("there is no other device"))
    }

    fn secret(&mut self, _: &Wanted<'_>) -> Result<String, Failure> {
        let host = "mail.example.org";
        let add = account_command(&["add", "ada@example.org", "--pop3", host, "--smtp", host]);
        accounts::run(&self.0.client(), add, &mut Typist(|| "secret")).unwrap();
        Err(ipc::unavailable("nobody filled in the page"))
    }
}

#[test]
fn an_abandoned_setup_leaves_the_account_another_session_finished() {
    let rig = Rig::start();
    let client = rig.client();
    let host = "mail.example.org";
    let add = account_command(&["add", "ada@example.org", "--pop3", host, "--smtp", host]);
    accounts::run(&client, add, &mut Abandoning(&rig)).unwrap();
    let Response::Accounts(known) = client.query(Query::Accounts).unwrap() else {
        panic!("no accounts");
    };
    assert_eq!(known.len(), 1);
    assert!(known[0].settings.is_some());
}

#[test]
fn known_providers_need_no_server_names() {
    let rig = Rig::start();
    let found = |args: &[&str]| {
        let accounts::Command::Add(add) = account_command(&[&["add"], args].concat()) else {
            panic!("not an addition");
        };
        let address = EmailAddress::parse(args[0]).unwrap();
        accounts::candidates(&rig.client(), &add, &address)
            .unwrap()
            .remove(0)
    };
    let ServerSettings::Imap(qq) = found(&["ada@qq.com"]) else {
        panic!("not IMAP");
    };
    assert_eq!(
        (qq.incoming.host.as_str(), qq.outgoing.host.as_str()),
        ("imap.qq.com", "smtp.qq.com")
    );
    assert_eq!(qq.auth, Auth::Password);
    let gmail = found(&["ada@gmail.com"]);
    assert!(matches!(gmail.auth(), Auth::OAuth2(_)));
    let ServerSettings::Imap(gmail) = found(&["ada@gmail.com", "--app-password"]) else {
        panic!("not IMAP");
    };
    assert_eq!(gmail.incoming.host, "imap.gmail.com");
    assert_eq!(gmail.auth, Auth::Password);
}

fn run(test: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test);
}

#[test]
fn mail_is_synced_listed_searched_and_read() {
    run(async {
        let rig = Rig::start().with_account("ada@example.org");
        let session = rig.session(false, false).await;
        let accounts = session.json("list_accounts", json!({})).await;
        assert_eq!(accounts[0]["send_as"], json!(["ada@example.org"]));
        assert_eq!(accounts[0]["protocol"], "pop3");
        let synced = session.json("sync_mail", json!({})).await;
        assert_eq!(synced[0]["state"], "up to date", "{synced}");

        let first = session.json("list_messages", json!({"limit": 1})).await;
        assert_eq!(first["messages"][0]["subject"], "Lunch");
        let second = session
            .json(
                "list_messages",
                json!({"limit": 1, "before_id": first["next_before_id"]}),
            )
            .await;
        assert_eq!(second["messages"][0]["subject"], "Invoice 42");
        let inbox = &second["messages"][0]["mailbox_id"];
        let folders = session.json("list_mailboxes", json!({})).await;
        assert!(
            folders
                .as_array()
                .unwrap()
                .iter()
                .any(|folder| folder["id"] == *inbox && folder["role"] == "inbox"),
            "{folders}"
        );

        // In the body only, and by date.
        let invoice = session.found(json!({"text": "zeppelin"})).await;
        assert_eq!(invoice["from"], "Grace <grace@example.org>");
        let lunch = session
            .found(json!({"since": "2026-12-02T00:00:00Z"}))
            .await;
        assert_eq!(lunch["subject"], "Lunch");
        let refused = session
            .call("search_messages", json!({"since": "yesterday"}))
            .await;
        assert!(refused.unwrap_err().contains("yesterday"));

        // After the last message the folder ends; after one that is gone it
        // is not known to.
        let last = json!({"before_id": invoice["id"]});
        let end = session.json("list_messages", last).await;
        assert_eq!(end, json!({"messages": []}));
        let gone = session
            .call("list_messages", json!({"before_id": 999}))
            .await;
        assert!(gone.unwrap_err().contains("without before_id"));

        let id = &invoice["id"];
        let whole = session
            .json("read_message", json!({"message_id": id}))
            .await;
        assert!(whole["text"].as_str().unwrap().contains("Please pay"));
        assert_eq!(whole["unread"], true, "reading marks nothing read");
        let start = session
            .json("read_message", json!({"message_id": id, "max_chars": 6}))
            .await;
        assert_eq!(start["text"], "Please");
        let rest = session
            .json(
                "read_message",
                json!({"message_id": id, "offset": start["next_offset"]}),
            )
            .await;
        assert!(rest["text"].as_str().unwrap().starts_with(" pay"));
        assert_eq!(rest["next_offset"], Value::Null);
        let missing = session
            .call("read_message", json!({"message_id": 999}))
            .await;
        assert!(missing.unwrap_err().contains("not found"));
    });
}

#[test]
fn an_attachment_is_shown_or_saved_only_inside_the_files_directory() {
    run(async {
        let rig = Rig::start().with_account("ada@example.org");
        let session = rig.session(true, false).await;
        session.json("sync_mail", json!({})).await;
        let id = session.found(json!({"subject": "invoice"})).await["id"].clone();
        let message = session
            .json("read_message", json!({"message_id": id}))
            .await;
        let part = |kind: &str| {
            let files = message["attachments"].as_array().unwrap();
            let file = files.iter().find(|file| file["mime_type"] == kind);
            json!({"message_id": id, "part": file.unwrap()["part"]})
        };
        let shown = session.call("get_attachment", part("text/csv")).await;
        assert_eq!(shown.unwrap().trim(), "a,b");

        let pdf = part("application/pdf");
        let closed = rig.session(false, false).await;
        let refused = closed.call("get_attachment", pdf.clone()).await;
        assert!(refused.unwrap_err().contains("--files-dir"));
        let said = session.call("get_attachment", pdf.clone()).await.unwrap();
        let saved = Path::new(said.strip_prefix("saved to ").unwrap());
        assert_eq!(
            saved.parent().unwrap(),
            rig.files.path().canonicalize().unwrap()
        );
        assert!(fs::read(saved).unwrap().starts_with(b"%PDF"));
        #[cfg(target_os = "macos")]
        assert!(xattr::get(saved, "com.apple.quarantine").unwrap().is_some());
        // The same file again is fine; another one is not replaced.
        session.call("get_attachment", pdf.clone()).await.unwrap();
        fs::write(saved, "mine").unwrap();
        session.call("get_attachment", pdf).await.unwrap_err();
        assert_eq!(fs::read(saved).unwrap(), b"mine");
    });
}

#[test]
fn a_reply_with_a_file_is_sent_once_in_its_conversation() {
    run(async {
        let rig = Rig::start().with_account("ada@example.org");
        let session = rig.session(true, false).await;
        session.json("sync_mail", json!({})).await;
        let lunch = session.found(json!({"subject": "lunch"})).await;
        fs::write(rig.files.path().join("menu.txt"), "soup").unwrap();
        let sent = session
            .json(
                "send_message",
                json!({
                    "to": ["Alan <alan@example.org>"],
                    "bcc": ["eve@example.org"],
                    "subject": "Re: Lunch",
                    "text": "Gladly.",
                    "reply_to_message_id": lunch["id"],
                    "attachments": ["menu.txt"],
                }),
            )
            .await;
        assert_eq!(sent, json!({"status": "sent"}));
        let relayed = rig.relay.taken.lock().unwrap().clone();
        let to_alan: Vec<_> = relayed
            .iter()
            .filter(|(envelope, _)| {
                envelope
                    .recipients
                    .iter()
                    .any(|to| to == "alan@example.org")
            })
            .collect();
        assert_eq!(to_alan.len(), 1);
        let (envelope, message) = to_alan[0];
        assert_eq!(envelope.from, "ada@example.org");
        assert!(message.contains("In-Reply-To: <lunch@example.org>"));
        assert!(message.contains("menu.txt"));
        assert!(!message.contains("eve@example.org"));
        assert_eq!(session.json("list_outbox", json!({})).await, json!([]));
    });
}

#[test]
fn what_cannot_be_sent_says_so_and_nothing_leaves() {
    run(async {
        let rig = Rig::start()
            .with_account("ada@example.org")
            .with_account("ada@example.net");
        let session = rig.session(true, false).await;
        let mail = |extra: Value| {
            let mut mail = json!({"to": ["alan@example.org"], "subject": "Hi", "text": "Hi"});
            let fields = extra.as_object().unwrap().clone();
            mail.as_object_mut().unwrap().extend(fields);
            mail
        };
        let refused = async |extra| session.call("send_message", mail(extra)).await.unwrap_err();
        // Two accounts: the sender is not guessed.
        assert!(refused(json!({})).await.contains("ada@example.net"));
        let as_other = refused(json!({"from": "eve@example.org"})).await;
        assert!(as_other.contains("no account sends as eve@example.org"));
        refused(json!({"from": "ada@example.org", "to": []})).await;
        fs::write(rig.data.path().join("secret"), "x").unwrap();
        for path in [
            rig.data.path().join("secret").display().to_string(),
            "../secret".to_owned(),
            "missing".to_owned(),
        ] {
            refused(json!({"from": "ada@example.org", "attachments": [path]})).await;
        }
        assert_eq!(session.json("list_outbox", json!({})).await, json!([]));

        // The server refuses it for good: it waits for a decision.
        let error = refused(json!({"from": "ada@example.org", "to": ["nobody@example.org"]})).await;
        assert!(error.contains("no such user"), "{error}");
        let outbox = session.json("list_outbox", json!({})).await;
        assert_eq!(outbox[0]["state"], "failed");
        session
            .call("cancel_outgoing", json!({"outbox_id": outbox[0]["id"]}))
            .await
            .unwrap();
        assert_eq!(session.json("list_outbox", json!({})).await, json!([]));
        assert!(rig.relay.taken.lock().unwrap().is_empty());

        // It may have arrived: the agent is not told that it did not.
        let error = refused(json!({"from": "ada@example.org", "to": ["lost@example.org"]})).await;
        assert!(error.contains("could not be confirmed"), "{error}");
        assert!(!error.contains("not sent"), "{error}");
    });
}

#[test]
fn a_message_that_reached_only_some_recipients_is_not_called_sent() {
    run(async {
        let rig = Rig::start().with_account("ada@example.org");
        *rig.relay.at_once.lock().unwrap() = Some(1);
        let session = rig.session(false, false).await;
        let mail = json!({
            "to": ["alan@example.org", "nobody@example.org"],
            "subject": "Hi",
            "text": "Hi",
        });
        let answer = session.json("send_message", mail).await;
        assert_eq!(answer["status"], "partly_sent", "{answer}");
        let note = answer["note"].as_str().unwrap();
        assert!(note.contains("no such user"), "{note}");
        assert!(note.contains("not tried again"), "{note}");
        let outbox = session.json("list_outbox", json!({})).await;
        assert_eq!(outbox[0]["id"], answer["outbox_id"]);
        assert_eq!(outbox[0]["state"], "failed");
        assert_eq!(outbox[0]["partly_delivered"], true);
        assert_eq!(outbox[0]["already_delivered"], Value::Null);
        let taken = rig.relay.taken.lock().unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].0.recipients, ["alan@example.org"]);
    });
}

#[test]
fn several_recipients_in_one_entry_are_refused_before_anything_is_queued() {
    run(async {
        let rig = Rig::start().with_account("ada@example.org");
        let session = rig.session(false, false).await;
        let mail = |to: &str| json!({"to": [to], "subject": "Hi", "text": "Hi"});
        for several in [
            "Bob <bob@example.org>, Alan <alan@example.org>",
            "\"Bob\" <bob@example.org>, \"Alan\" <alan@example.org>",
            "bob@example.org, Alan <alan@example.org>",
            "bob@example.org, alan@example.org",
            "Smith, Alan <alan@example.org>",
        ] {
            let refused = session.call("send_message", mail(several)).await;
            refused.unwrap_err();
        }
        assert_eq!(session.json("list_outbox", json!({})).await, json!([]));
        assert!(rig.relay.taken.lock().unwrap().is_empty());

        // A quoted name may hold what separates mailboxes elsewhere.
        let named = mail("\"Smith, \\\"Al\\\" Alan\" <alan@example.org>");
        let sent = session.json("send_message", named).await;
        assert_eq!(sent, json!({"status": "sent"}));
        let taken = rig.relay.taken.lock().unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].0.recipients, ["alan@example.org"]);
    });
}

#[test]
fn the_engine_stays_until_mail_that_waits_for_its_server_has_left() {
    run(async {
        let rig = Rig::start().with_account("ada@example.org");
        let session = rig.session(false, false).await;
        rig.relay.down.store(true, Ordering::SeqCst);
        let mail = json!({"to": ["alan@example.org"], "subject": "Hi", "text": "Hi"});
        let queued = session.json("send_message", mail).await;
        assert_eq!(queued["status"], "queued", "{queued}");
        // Each sync tries again, so for moments it is being sent.
        tokio::time::timeout(Duration::from_secs(10), async {
            while session.json("list_outbox", json!({})).await[0]["state"] != "retrying" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let (stopped, stops) = mpsc::channel();
        let service = Arc::clone(&rig.service);
        thread::spawn(move || {
            service.wait_until_idle(Duration::from_millis(500));
            stopped.send(()).unwrap();
        });
        stops.recv_timeout(Duration::from_millis(1200)).unwrap_err();
        rig.relay.down.store(false, Ordering::SeqCst);
        session.json("sync_mail", json!({})).await;
        stops.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(rig.relay.taken.lock().unwrap().len(), 1);
    });
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_files_directory_is_not_attached() {
    run(async {
        let rig = Rig::start().with_account("ada@example.org");
        fs::write(rig.data.path().join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(
            rig.data.path().join("secret"),
            rig.files.path().join("innocent.txt"),
        )
        .unwrap();
        let error = rig
            .session(true, false)
            .await
            .call(
                "send_message",
                json!({"to": ["a@example.org"], "subject": "", "text": "", "attachments": ["innocent.txt"]}),
            )
            .await
            .unwrap_err();
        assert!(error.contains("outside"), "{error}");
    });
}

#[test]
fn a_read_only_server_offers_no_way_to_send() {
    run(async {
        let rig = Rig::start();
        let all = rig.session(false, false).await.tools().await;
        let reading = rig.session(false, true).await.tools().await;
        let mut kept: Vec<_> = all.difference(&reading).cloned().collect();
        kept.sort();
        assert_eq!(kept, ["cancel_outgoing", "remove_account", "send_message"]);
    });
}

#[test]
fn sessions_share_one_engine() {
    run(async {
        let rig = Rig::start().with_account("ada@example.org");
        let (one, two) = tokio::join!(rig.session(false, false), rig.session(false, true));
        one.json("sync_mail", json!({})).await;
        let (left, right) = tokio::join!(
            one.json("list_messages", json!({})),
            two.json("list_messages", json!({}))
        );
        assert_eq!(left, right);
        assert_eq!(left["messages"].as_array().unwrap().len(), 2);
    });
}

#[test]
fn old_and_new_callers_follow_the_same_outbox_through_cancellation_and_delivery() {
    use fluxmail_proto::{Event, OutboxState};

    run(async {
        let rig = Rig::start().with_account("ada@example.org");
        let session = rig.session(false, false).await;
        for subject in ["keep", "cancel"] {
            let mail = json!({"to": ["nobody@example.org"], "subject": subject, "text": "Hi"});
            session.call("send_message", mail).await.unwrap_err();
        }
        let Response::Outbox(queued) = rig.client().query(Query::Outbox).unwrap() else {
            panic!("no outbox");
        };
        let [keep, cancel] = queued.as_slice() else {
            panic!("expected both refused messages");
        };

        let mut old = rig.legacy_events();
        let mut new = rig.client().events().unwrap();

        // The very first event is a removal. The older reader still needs
        // the other entry that was already there when it subscribed.
        rig.client()
            .execute(Command::CancelOutgoing { id: cancel.id })
            .unwrap();
        let mail = json!({"to": ["alan@example.org"], "subject": "deliver", "text": "Hi"});
        assert_eq!(session.json("send_message", mail).await["status"], "sent");

        let relevant = |event: &Event| {
            matches!(
                event,
                Event::OutboxChanged(_)
                    | Event::OutboxUpserted(_)
                    | Event::OutboxRemoved { .. }
                    | Event::OutgoingCanceled { .. }
                    | Event::MessageSent { .. }
            )
        };
        let mut snapshots =
            std::iter::from_fn(|| Some(ipc::read_line(&mut old).unwrap())).filter(relevant);
        let mut queue = std::collections::VecDeque::from(queued.clone());
        let mut working = false;
        let mut removed = Vec::new();
        loop {
            let event = new.next().await.unwrap();
            if !relevant(&event) {
                continue;
            }
            let previous = snapshots.next().unwrap();
            match &event {
                Event::OutboxUpserted(item) => {
                    working |= item.subject == "deliver" && item.state == OutboxState::Working;
                }
                Event::OutboxRemoved { id } => removed.push(*id),
                Event::OutboxChanged(_) => {}
                _ => {
                    assert_eq!(previous, event);
                    if let Event::MessageSent { id, .. } = event {
                        assert_eq!(removed, [cancel.id, id]);
                        break;
                    }
                    continue;
                }
            }
            event.apply_outbox(&mut queue);
            assert_eq!(
                previous,
                Event::OutboxChanged(queue.iter().cloned().collect())
            );
        }
        assert!(working);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.front(), Some(keep));
    });
}

#[test]
fn a_legacy_subscriber_sees_complete_snapshots_when_a_saved_draft_is_replaced() {
    use fluxmail_proto::{ComposeId, DraftSource, Event, OutboxKind, OutboxState};

    run(async {
        let rig = Rig::start().with_account("ada@example.org");
        let session = rig.session(false, false).await;
        let mail = json!({"to": ["nobody@example.org"], "subject": "keep", "text": "Hi"});
        session.call("send_message", mail).await.unwrap_err();
        let client = rig.client();
        let Response::Outbox(queued) = client.query(Query::Outbox).unwrap() else {
            panic!("no outbox");
        };
        let [keep] = queued.as_slice() else {
            panic!("expected one refused message");
        };
        let compose = ComposeId(81);
        let Response::EditableDraft(edit) = client
            .query(Query::EditableDraft {
                source: DraftSource::Outbox(keep.id),
                compose,
            })
            .unwrap()
        else {
            panic!("expected an editable message");
        };
        let mut draft = edit.draft;
        draft.text = Some(edit.text);
        let mut old = rig.legacy_events();
        let mut replaces = None;
        for subject in ["First draft", "Replacement"] {
            draft.subject = subject.to_owned();
            client
                .execute(Command::SaveDraft {
                    draft: draft.clone(),
                    replaces,
                })
                .unwrap();
            let mut changes = Vec::new();
            let (saved, message) = loop {
                match ipc::read_line(&mut old).unwrap() {
                    Event::OutboxChanged(items) => changes.push(items),
                    Event::OutboxUpserted(_) | Event::OutboxRemoved { .. } => {
                        panic!("a legacy reader received a delta")
                    }
                    Event::DraftSaved {
                        id,
                        compose: editor,
                        message,
                    } => {
                        assert_eq!(editor, compose);
                        break (id, message);
                    }
                    _ => {}
                }
            };
            let [initial, active, finished] = changes.as_slice() else {
                panic!("expected enqueue, claim and removal");
            };
            for (items, state) in [
                (initial, OutboxState::Queued),
                (active, OutboxState::Working),
            ] {
                let [other, save] = items.as_slice() else {
                    panic!("expected the earlier entry and this save");
                };
                assert_eq!(other, keep);
                assert_eq!(save.id, saved);
                assert_eq!(save.kind, OutboxKind::SaveDraft);
                assert_eq!(save.compose, compose);
                assert_eq!(save.subject, subject);
                assert_eq!(save.state, state);
            }
            assert_eq!(finished, &queued);
            assert_ne!(replaces, Some(message));
            replaces = Some(message);
        }
    });
}

#[test]
fn a_caller_without_the_token_is_not_answered() {
    let rig = Rig::start();
    let path = rig.data.path().join("endpoint.json");
    let mut endpoint: ipc::Endpoint = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    rig.client().query(Query::Accounts).unwrap();
    endpoint.token = "0".repeat(endpoint.token.len());
    ipc::write_endpoint(rig.data.path(), &endpoint).unwrap();
    rig.client().query(Query::Accounts).unwrap_err();
}

#[test]
fn the_engine_stops_once_every_caller_left_and_takes_none_after_that() {
    let rig = Rig::start();
    let events = rig.client().events().unwrap();
    let (stopped, stops) = mpsc::channel();
    let service = Arc::clone(&rig.service);
    thread::spawn(move || {
        service.wait_until_idle(Duration::from_millis(50));
        stopped.send(()).unwrap();
    });
    // A subscriber holds it, however quiet it is.
    stops.recv_timeout(Duration::from_millis(300)).unwrap_err();
    drop(events);
    stops.recv_timeout(Duration::from_secs(5)).unwrap();
    rig.client().query(Query::Accounts).unwrap_err();
}
