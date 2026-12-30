//! The mail engine with the native services of this machine: SQLite, the
//! system keychain, the network and the file system.
//!
//! Every native program that hosts an engine in its own process opens it
//! here. One database has one engine at a time: the engine's workers claim
//! queued mail among themselves only, so a second process on the same file
//! could send a message twice. Each program therefore keeps its own database
//! and its own keychain service name.

mod certificates;
mod files;
mod keychain;
mod network;
mod oauth;
pub mod quarantine;
mod unsubscribe;

use std::{path::Path, sync::Arc};

use fluxmail_autoconfig::Autoconfig;
use fluxmail_carddav::CardDavConnector;
use fluxmail_crypto::Cryptography;
use fluxmail_engine::{
    Crypto, Discovery, DiscoveryError, Engine, EngineOptions, Secrets, Services, Storage,
    SystemClock,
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
use fluxmail_oauth::CloudAuthorizer;
use fluxmail_pop3::Pop3Connector;
use fluxmail_proto::{CertificateInfo, EmailAddress, Failure, ServerSettings};
use fluxmail_sieve::ManageSieveConnector;
use fluxmail_smtp::SmtpSubmitter;
use fluxmail_store_sqlite::SqliteStorage;
use fluxmail_translate::TranslatorService;

use certificates::HttpCertificates;
use files::NativeFiles;
use network::SharedNetwork;
use oauth::NativeAuthorizer;
use unsubscribe::OneClickHttp;

pub use fluxmail_oauth::CloudMailboxes;
pub use keychain::Keychain;
pub use network::read_certificates;

/// The S/MIME authorities `pem` holds, read as the engine reads them when they
/// are added, so that a person can judge every one of them before that.
pub fn read_smime_authorities(pem: &str) -> Result<Vec<CertificateInfo>, String> {
    Ok(Cryptography::default()
        .authorities(pem.as_bytes())
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|authority| authority.info)
        .collect())
}

/// Opens the engine over the database at `database`, or over one in memory
/// with `None`. Its configured accounts start syncing at once. Blocks on
/// SQLite.
///
/// `discover` looks up the servers of new addresses on the network. `cloud`
/// is FluxMail's service, which signs in to Gmail and Outlook.
pub fn open(
    database: Option<&Path>,
    secrets: Keychain,
    discover: bool,
    cloud: Option<Arc<CloudMailboxes>>,
) -> Result<Engine, Failure> {
    let storage = match database {
        Some(path) => SqliteStorage::open(path),
        None => SqliteStorage::open_in_memory(),
    }
    .map_err(Failure::from)?;
    Ok(Engine::new(
        Services {
            // The folder of the database is the program's own.
            scratch: database.and_then(Path::parent).map(Path::to_owned),
            ..services(Box::new(storage), Box::new(secrets), discover, cloud)
        },
        EngineOptions::default(),
    ))
}

/// The native services over `storage` and `secrets`; see [`open`].
pub fn services(
    storage: Box<dyn Storage>,
    secrets: Box<dyn Secrets>,
    discover: bool,
    cloud: Option<Arc<CloudMailboxes>>,
) -> Services {
    // One network for the whole process: the engine updates it from the
    // settings it keeps, and every connector and HTTP client reads it when
    // it connects.
    let network = Network::new();
    // The resolvers discovery asks, in its order.
    let dns: Arc<dyn Dns> = Arc::new(DohResolver::new(&network, Autoconfig::DEFAULT_RESOLVERS));
    let own = Box::new(NativeAuthorizer::new(network.clone()));
    Services {
        storage,
        secrets,
        connector: Box::new(ImapConnector::new(network.clone())),
        pop3: Box::new(Pop3Connector::new(network.clone())),
        jmap: Box::new(JmapConnector::new(network.clone())),
        graph: Box::new(GraphConnector::new(network.clone())),
        gmail: Box::new(GmailConnector::new(network.clone())),
        submitter: Box::new(SmtpSubmitter::new(network.clone())),
        sieve: Box::new(ManageSieveConnector::new(network.clone())),
        authorizer: match cloud {
            Some(mailboxes) => Box::new(CloudAuthorizer::new(
                own,
                &network,
                mailboxes,
                Arc::new(SystemClock),
            )),
            None => own,
        },
        crypto: Box::new(Cryptography::new(Arc::new(SystemClock))),
        unsubscribe_http: Box::new(OneClickHttp::new(network.clone(), Arc::clone(&dns))),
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
        scratch: None,
        network: Box::new(SharedNetwork(network)),
        clock: Box::new(SystemClock),
    }
}

/// Server discovery that knows no servers.
struct Offline;

impl Discovery for Offline {
    fn discover(&self, _: &EmailAddress) -> Result<Vec<ServerSettings>, DiscoveryError> {
        Ok(Vec::new())
    }
}
