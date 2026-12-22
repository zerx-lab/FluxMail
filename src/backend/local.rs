//! The in-process engine over SQLite, the system keychain and native mail transports.

use std::{path::PathBuf, rc::Rc, sync::Arc};

use async_channel::Receiver;
use fluxmail_autoconfig::Autoconfig;
use fluxmail_carddav::CardDavConnector;
use fluxmail_crypto::Cryptography;
use fluxmail_engine::{
    Crypto, Discovery, DiscoveryError, Engine, EngineOptions, Services, SystemClock,
};
use fluxmail_gmail::GmailConnector;
use fluxmail_graph::GraphConnector;
use fluxmail_imap::ImapConnector;
use fluxmail_jmap::JmapConnector;
use fluxmail_ldap::LdapConnector;
use fluxmail_mailauth::{
    Authenticator, DkimListVerifier, Dns, DohResolver, HttpsClient, RevocationClient,
};
use fluxmail_net::Network;
use fluxmail_pop3::Pop3Connector;
use fluxmail_proto::{
    CertificateInfo, Command, EmailAddress, Event, Failure, FailureKind, Query, Response,
    ServerSettings,
};
use fluxmail_sieve::ManageSieveConnector;
use fluxmail_smtp::SmtpSubmitter;
use fluxmail_store_sqlite::SqliteStorage;
use fluxmail_translate::TranslatorService;
use nsh_core::prelude::{blocking, data_dir};

use super::{
    Backend, BoxFuture, SharedBackend, certificates::HttpCertificates, files::NativeFiles,
    keychain::Keychain, network::SharedNetwork, oauth::NativeAuthorizer, unsubscribe::OneClickHttp,
};

/// The database's file name inside the app's data directory.
const DATABASE_FILE: &str = "fluxmail.sqlite";

/// The S/MIME authorities `pem` holds, read as the engine reads them when they
/// are added, so that a person can judge every one of them before that.
pub(crate) fn read_smime_authorities(pem: &str) -> Result<Vec<CertificateInfo>, String> {
    Ok(Cryptography::default()
        .authorities(pem.as_bytes())
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|authority| authority.info)
        .collect())
}

/// Opens the backend of the platform's data directory.
///
/// Call it where the app's ambient data is readable (a component body or a
/// handler); the database itself opens on a blocking thread. A platform
/// without a data directory fails with [`FailureKind::Unavailable`] rather
/// than keeping mail nowhere.
pub(crate) fn open_default() -> BoxFuture<Result<SharedBackend, Failure>> {
    let path = data_dir().map(|dir| dir.join(DATABASE_FILE));
    Box::pin(async move {
        let path = path.ok_or_else(|| {
            Failure::new(
                FailureKind::Unavailable,
                "this device has no data directory for FluxMail",
            )
        })?;
        let backend = LocalBackend::open(Some(path), Keychain::system(), true).await?;
        Ok(Rc::new(backend) as SharedBackend)
    })
}

/// Opens the backend with an in-memory credential store so integration tests
/// never touch the machine's system keychain, and without looking up servers
/// on the network, so adding an account always asks for them. Falls back to
/// in-memory SQLite when no `data_dir` is configured (such as TSX headless
/// runs).
pub(crate) fn open_ephemeral() -> BoxFuture<Result<SharedBackend, Failure>> {
    let path = data_dir().map(|dir| dir.join(DATABASE_FILE));
    Box::pin(async move {
        let backend = LocalBackend::open(path, Keychain::memory(), false).await?;
        Ok(Rc::new(backend) as SharedBackend)
    })
}

/// Server discovery that knows no servers.
struct Offline;

impl Discovery for Offline {
    fn discover(&self, _: &EmailAddress) -> Result<Vec<ServerSettings>, DiscoveryError> {
        Ok(Vec::new())
    }
}

/// An [`Engine`] in this process. Its calls block on SQLite, so each runs on
/// a blocking thread and the UI thread only awaits it.
struct LocalBackend {
    engine: Arc<Engine>,
}

impl LocalBackend {
    /// `discover` looks up the servers of new addresses on the network.
    async fn open(
        path: Option<PathBuf>,
        secrets: Keychain,
        discover: bool,
    ) -> Result<Self, Failure> {
        let engine = run_blocking(move || {
            let storage = match path {
                Some(path) => SqliteStorage::open(&path),
                None => SqliteStorage::open_in_memory(),
            }
            .map_err(Failure::from)?;
            // One network for the whole process: the engine updates it from
            // the settings it keeps, and every connector and HTTP client
            // reads it when it connects.
            let network = Network::new();
            // The resolvers discovery asks, in its order.
            let dns: Arc<dyn Dns> =
                Arc::new(DohResolver::new(&network, Autoconfig::DEFAULT_RESOLVERS));
            Ok(Engine::new(
                Services {
                    storage: Box::new(storage),
                    secrets: Box::new(secrets),
                    connector: Box::new(ImapConnector::new(network.clone())),
                    pop3: Box::new(Pop3Connector::new(network.clone())),
                    jmap: Box::new(JmapConnector::new(network.clone())),
                    graph: Box::new(GraphConnector::new(network.clone())),
                    gmail: Box::new(GmailConnector::new(network.clone())),
                    submitter: Box::new(SmtpSubmitter::new(network.clone())),
                    sieve: Box::new(ManageSieveConnector::new(network.clone())),
                    authorizer: Box::new(NativeAuthorizer::new(network.clone())),
                    crypto: Box::new(Cryptography::new(Arc::new(SystemClock))),
                    unsubscribe_http: Box::new(OneClickHttp::new(
                        network.clone(),
                        Arc::clone(&dns),
                    )),
                    list_verifier: Box::new(DkimListVerifier::new(
                        Arc::new(SystemClock),
                        Arc::clone(&dns),
                    )),
                    mail_auth: Box::new(Authenticator::new(
                        Arc::new(SystemClock),
                        Arc::clone(&dns),
                        Arc::new(HttpsClient::new(&network)),
                        Arc::new(RevocationClient::new(&network)),
                    )),
                    discovery: if discover {
                        Box::new(Autoconfig::new(&network))
                    } else {
                        Box::new(Offline)
                    },
                    certificates: Box::new(HttpCertificates::new(network.clone(), dns)),
                    directory: Box::new(LdapConnector::new(network.clone())),
                    addressbook: Box::new(CardDavConnector::new(network.clone())),
                    files: Box::new(NativeFiles),
                    translator: Box::new(TranslatorService::new(network.clone())),
                    network: Box::new(SharedNetwork(network)),
                    clock: Box::new(SystemClock),
                },
                EngineOptions::default(),
            ))
        })
        .await?;
        Ok(Self {
            engine: Arc::new(engine),
        })
    }
}

impl Backend for LocalBackend {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        let engine = Arc::clone(&self.engine);
        Box::pin(run_blocking(move || {
            engine.query(query).map_err(Failure::from)
        }))
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        let engine = Arc::clone(&self.engine);
        Box::pin(run_blocking(move || {
            engine.execute(command).map_err(Failure::from)
        }))
    }

    fn subscribe(&self) -> Receiver<Event> {
        self.engine.subscribe()
    }
}

/// Runs `work` on a blocking thread. A worker that panicked or was cancelled
/// is the engine's defect, not the caller's: it becomes an internal failure.
async fn run_blocking<R: Send + 'static>(
    work: impl FnOnce() -> Result<R, Failure> + Send + 'static,
) -> Result<R, Failure> {
    blocking(work).await.unwrap_or_else(|error| {
        Err(Failure::new(
            FailureKind::Internal,
            format!("the engine's worker stopped: {error}"),
        ))
    })
}
