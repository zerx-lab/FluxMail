use std::path::PathBuf;
use std::time::Duration;

use fluxmail_proto::{TranslationRequest, TranslationResult};

use crate::{
    AddressBookConnector, Authorizer, Clock, Connector, Crypto, DirectoryConnector, Discovery,
    Files, MailAuth, Network, PopConnector, RemoteError, RemoteErrorKind, Secrets, SieveConnector,
    Storage, StoreConnector, Submitter,
};

/// Posts an RFC 8058 one-click unsubscribe request to an HTTPS endpoint.
pub trait UnsubscribeHttp: Send + Sync {
    /// Offline check for a page or POST target. The transport must still
    /// enforce its address policy on the actual connection.
    fn allows_url(&self, url: &str) -> bool;

    fn post_one_click(&self, url: &str) -> Result<(), fluxmail_proto::UnsubscribeError>;
}

/// Checks whether a DKIM signature authenticates the one-click list headers.
pub trait ListVerifier: Send + Sync {
    /// `receiving` and `arrived_at` are as for
    /// [`MailAuth::authenticate`](crate::MailAuth::authenticate): the time
    /// the message was received decides whether a signature had expired.
    fn permits_one_click(
        &self,
        raw: &[u8],
        receiving: &[String],
        arrived_at: Option<i64>,
    ) -> Result<bool, RemoteError>;
}

/// Fetches what a certificate points to (an issuer certificate, an OCSP
/// response, a revocation list) and the OpenPGP keys a Web Key Directory or
/// a keyserver serves for an address, and posts the person's own public
/// keys to a keyserver they chose; also fetches the website icons of sender
/// domains. The URLs come from certificates a stranger may have made, from
/// addresses in received mail or from the pages of their sites, so an
/// implementation must not let them reach into the person's own network, and
/// must bound the size and the time of an answer.
pub trait CertificateFetcher: Send + Sync {
    /// What `url` answers, for an `http` or `https` URL, its redirects
    /// followed. An HTTP error is an answer too.
    fn fetch(&self, url: &str) -> Result<HttpAnswer, RemoteError>;

    /// The body at `url`, as [`fetch`](Self::fetch) gets it.
    fn get(&self, url: &str) -> Result<Vec<u8>, RemoteError> {
        self.fetch(url)?.into_body()
    }

    /// The answer to `body`, posted to `url` as `content_type`.
    fn post(&self, url: &str, content_type: &str, body: &[u8]) -> Result<Vec<u8>, RemoteError>;
}

/// What a web server answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpAnswer {
    /// Where the answer came from, after any redirects: what a relative link
    /// in `body` starts from.
    pub url: String,
    pub status: u16,
    /// Empty when `status` is an error.
    pub body: Vec<u8>,
}

impl HttpAnswer {
    /// The body, unless the status is an error.
    pub fn into_body(self) -> Result<Vec<u8>, RemoteError> {
        if self.status < 400 {
            Ok(self.body)
        } else {
            Err(RemoteError::new(
                RemoteErrorKind::Protocol,
                format!("the server answered HTTP {}", self.status),
            ))
        }
    }
}

/// Translates text segments through an external translation service.
pub trait Translator: Send + Sync {
    fn translate(&self, request: &TranslationRequest) -> Result<TranslationResult, RemoteError>;
}

/// What an [`Engine`](crate::Engine) is built from: the host chooses each.
pub struct Services {
    pub storage: Box<dyn Storage>,
    pub secrets: Box<dyn Secrets>,
    pub connector: Box<dyn Connector>,
    pub pop3: Box<dyn PopConnector>,
    pub jmap: Box<dyn StoreConnector>,
    pub graph: Box<dyn StoreConnector>,
    pub gmail: Box<dyn StoreConnector>,
    pub submitter: Box<dyn Submitter>,
    pub sieve: Box<dyn SieveConnector>,
    pub authorizer: Box<dyn Authorizer>,
    pub crypto: Box<dyn Crypto>,
    pub unsubscribe_http: Box<dyn UnsubscribeHttp>,
    pub list_verifier: Box<dyn ListVerifier>,
    pub mail_auth: Box<dyn MailAuth>,
    pub discovery: Box<dyn Discovery>,
    pub network: Box<dyn Network>,
    pub clock: Box<dyn Clock>,
    pub certificates: Box<dyn CertificateFetcher>,
    pub directory: Box<dyn DirectoryConnector>,
    pub addressbook: Box<dyn AddressBookConnector>,
    pub files: Box<dyn Files>,
    pub translator: Box<dyn Translator>,
    /// The folder for the unnamed files of attachments being written, which
    /// has to be private to the program. `None` is the system's temporary
    /// folder, which apps cannot write to on Android before 13.
    pub scratch: Option<PathBuf>,
}

/// How an [`Engine`](crate::Engine) syncs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineOptions {
    /// The pause between an account's syncs.
    pub poll_interval: Duration,
    /// The pause between lightweight inbox-only checks between full syncs.
    /// Disabled when greater than or equal to [`poll_interval`](Self::poll_interval)
    /// or the server's minimum poll interval.
    pub inbox_poll_interval: Duration,
    /// The wait after an account's first failed sync (or failed listener
    /// connection) before the retry. Each further failure in a row doubles
    /// it, up to [`retry_cap`](Self::retry_cap), and a success resets it.
    /// The wait is cut by up to half at random, and is never shorter than
    /// what the server asked for.
    pub retry_base: Duration,
    /// The longest wait between retries of a failing account.
    pub retry_cap: Duration,
    /// How many of a mailbox's newest messages the first sync fetches, and
    /// how far back later syncs follow flags and deletions.
    pub sync_window: u32,
    /// The longest a body fetch waits for its account's sync worker.
    pub fetch_timeout: Duration,
    /// Whether an account whose server offers IDLE keeps a second
    /// connection waiting on its inbox, syncing it as soon as mail arrives.
    pub idle: bool,
    /// How long one IDLE wait lasts before it is renewed; servers drop idle
    /// connections after 30 minutes.
    pub idle_timeout: Duration,
    /// How many IDLE connections an account whose server offers IDLE but
    /// not NOTIFY keeps at most: one waits on the inbox, the others on
    /// Sent, Drafts and the other mailboxes that hold unread mail. A server
    /// that refuses more connections than it allows costs only the extra
    /// ones. 1 waits on the inbox alone.
    pub idle_connections: u32,
    /// On servers without CONDSTORE a mailbox whose status did not change is
    /// skipped, which misses flags changed elsewhere other than `\Seen`:
    /// every this many rounds, such mailboxes have their flags compared
    /// anyway.
    pub flag_check_rounds: u32,
    /// How many bytes of decoded attachments storage keeps for messages
    /// whose body is not stored whole: the oldest are dropped past this.
    pub part_cache_bytes: u64,
    /// A message whose attachments weigh this many encoded bytes or more has
    /// its text and structure downloaded and its attachments left on the
    /// server until asked for; a lighter one is downloaded whole.
    pub whole_message_bytes: u32,
    /// A message lighter than this many bytes has its body downloaded in
    /// the background after a sync, when its server gives no preview with
    /// the listing (IMAP without PREVIEW), so that lists can show it. A
    /// heavier message waits until it is asked for. Never more than
    /// [`whole_message_bytes`](Self::whole_message_bytes) allows; 0 turns
    /// the download off.
    pub prefetch_bytes: u32,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(120),
            inbox_poll_interval: Duration::from_secs(60),
            retry_base: Duration::from_secs(30),
            retry_cap: Duration::from_secs(30 * 60),
            sync_window: 200,
            fetch_timeout: Duration::from_secs(60),
            idle: true,
            idle_timeout: Duration::from_secs(600),
            idle_connections: 3,
            flag_check_rounds: 15,
            part_cache_bytes: 256 * 1024 * 1024,
            whole_message_bytes: 512 * 1024,
            prefetch_bytes: 256 * 1024,
        }
    }
}
