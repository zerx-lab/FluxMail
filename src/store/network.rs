//! How connections are routed, whom they trust, and the changes that wait
//! for a server.

use fluxmail_proto::{
    AccountId, CertificateInfo, Command, Endpoint, Mailbox, NetworkSettings, NewProxy,
    NewProxyRoute, OperationId, PendingOperation, PinKind, ProxyMode, Query, Response, Security,
    ServerProtocol, ServerSettings, SystemProxy,
};

use super::{Message, Store};

/// A server whose certificate can be looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Server {
    pub(crate) protocol: ServerProtocol,
    pub(crate) endpoint: Endpoint,
}

impl Server {
    fn new(protocol: ServerProtocol, endpoint: &Endpoint) -> Self {
        Self {
            protocol,
            endpoint: endpoint.clone(),
        }
    }

    fn https(host: &str, port: u16) -> Self {
        Self {
            protocol: ServerProtocol::Https,
            endpoint: Endpoint {
                host: host.to_owned(),
                port,
                security: Security::Tls,
            },
        }
    }

    /// The servers `settings` name that present a certificate, incoming
    /// first.
    pub(crate) fn of(settings: &ServerSettings) -> Vec<Self> {
        let incoming = match settings {
            ServerSettings::Imap(imap) => Some(Self::new(ServerProtocol::Imap, &imap.incoming)),
            ServerSettings::Pop3(pop3) => Some(Self::new(ServerProtocol::Pop3, &pop3.incoming)),
            ServerSettings::Jmap(jmap) => url::Url::parse(&jmap.session_url).ok().and_then(|url| {
                let host = url.host_str()?.trim_matches(['[', ']']);
                Some(Self::https(host, url.port_or_known_default()?))
            }),
            ServerSettings::Gmail(_) => Some(Self::https("gmail.googleapis.com", 443)),
            ServerSettings::Graph(_) => Some(Self::https("graph.microsoft.com", 443)),
        };
        let outgoing = settings
            .smtp()
            .map(|endpoint| Self::new(ServerProtocol::Smtp, endpoint));
        let sieve = settings
            .sieve()
            .map(|endpoint| Self::new(ServerProtocol::ManageSieve, endpoint));
        incoming
            .into_iter()
            .chain(outgoing)
            .chain(sieve)
            .filter(|server| server.endpoint.security != Security::Plain)
            .collect()
    }
}

/// A certificate to judge: where to fetch it, and what brought it up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CertificateCheck {
    /// The servers that may have presented it; none asks for one.
    pub(crate) servers: Vec<Server>,
    /// The SHA-256 of the certificate a connection refused.
    pub(crate) refused: Option<String>,
    /// The account whose connection it was: the certificate is fetched by
    /// its route, and it syncs again once the certificate is trusted.
    pub(crate) account: Option<AccountId>,
}

impl CertificateCheck {
    /// The check for a refusal, whose `message` names the certificate's
    /// SHA-256 (`FailureKind::UntrustedCertificate`).
    pub(super) fn refused(message: &str) -> Self {
        Self {
            refused: message
                .split(|c: char| !c.is_ascii_hexdigit())
                .find(|word| word.len() == 64)
                .map(str::to_ascii_uppercase),
            ..Self::default()
        }
    }
}

impl Message {
    /// The message for a failure of an account with `settings`: a refused
    /// certificate is one of their servers'. `account` is the account, where
    /// it stays.
    pub(super) fn at(self, settings: &ServerSettings, account: Option<AccountId>) -> Self {
        match self {
            Self::Certificate(mut check) => {
                check.servers = Server::of(settings);
                check.account = account;
                Self::Certificate(check)
            }
            message => message,
        }
    }

    /// Names the account a refused certificate was met for, leaving the
    /// servers as they are.
    pub(super) fn of_account(mut self, id: AccountId) -> Self {
        if let Self::Certificate(check) = &mut self {
            check.account = Some(id);
        }
        self
    }
}

impl Store {
    pub(super) fn with_servers(self, account: AccountId, message: Message) -> Message {
        let settings = self.accounts.with_untracked(|accounts| {
            accounts
                .iter()
                .find(|known| known.id == account)
                .and_then(|known| known.settings.clone())
        });
        match settings {
            Some(settings) => message.at(&settings, Some(account)),
            None => message,
        }
    }

    /// The network settings; `None` until [`Self::load_network`] had them
    /// (tracked).
    pub(crate) fn network(self) -> Option<NetworkSettings> {
        self.network.get()
    }

    /// Asks for the network settings unless they are here. An event that
    /// arrives meanwhile is newer than the answer and wins.
    pub(crate) async fn load_network(self) -> Result<(), Message> {
        if self.network.with_untracked(Option::is_some) {
            return Ok(());
        }
        match self.request(Query::NetworkSettings).await? {
            Response::NetworkSettings(settings) => {
                if self.network.with_untracked(Option::is_none) {
                    self.network.set(Some(settings));
                }
                Ok(())
            }
            _ => Err(unexpected("network settings")),
        }
    }

    /// The proxy "follow system" follows, read from the system now.
    pub(crate) async fn system_proxy(self) -> Result<SystemProxy, Message> {
        match self.request(Query::SystemProxy).await? {
            Response::SystemProxy(found) => Ok(found),
            _ => Err(unexpected("system proxy")),
        }
    }

    pub(crate) async fn follow_system_proxy(self) -> Result<(), Message> {
        self.send(Command::SetProxyMode {
            mode: ProxyMode::System,
        })
        .await
    }

    /// Forgets the custom proxy first: until the mode changes nothing goes
    /// through a proxy the person has just given up.
    pub(crate) async fn connect_directly(self) -> Result<(), Message> {
        self.send(Command::SetProxy { proxy: None }).await?;
        self.send(Command::SetProxyMode {
            mode: ProxyMode::Manual,
        })
        .await
    }

    /// Routes connections through the custom proxy, changing it and the
    /// destinations that skip it where given. The mode turns last, so a
    /// refused change leaves connections as they were routed.
    pub(crate) async fn use_custom_proxy(
        self,
        proxy: Option<NewProxy>,
        bypass: Option<Vec<String>>,
    ) -> Result<(), Message> {
        if let Some(rules) = bypass {
            self.send(Command::SetProxyBypass { rules }).await?;
        }
        if proxy.is_some() {
            self.send(Command::SetProxy { proxy }).await?;
        }
        self.send(Command::SetProxyMode {
            mode: ProxyMode::Manual,
        })
        .await
    }

    /// Routes one account its own way; `None` follows the app's proxy.
    pub(crate) async fn set_account_proxy(
        self,
        account: AccountId,
        route: Option<NewProxyRoute>,
    ) -> Result<(), Message> {
        self.send(Command::SetAccountProxy { account, route }).await
    }

    /// The servers of every account, each once (tracked).
    pub(crate) fn known_servers(self) -> Vec<Server> {
        self.accounts.with(|accounts| {
            let mut servers: Vec<Server> = Vec::new();
            for server in accounts
                .iter()
                .filter_map(|account| account.settings.as_ref())
                .flat_map(Server::of)
            {
                if !servers.contains(&server) {
                    servers.push(server);
                }
            }
            servers
        })
    }

    /// The certificate waiting for a person's judgment (tracked).
    pub(crate) fn certificate_check(self) -> Option<CertificateCheck> {
        self.certificate_check.get()
    }

    /// Opens the certificate check over whatever is open.
    pub(crate) fn check_certificate(self, check: CertificateCheck) {
        self.certificate_check.set(Some(check));
    }

    pub(crate) fn close_certificate_check(self) {
        self.certificate_check.set(None);
    }

    /// The account to reach `server` for where nothing names one: an account
    /// that uses that host and port, one with a proxy of its own before the
    /// others.
    pub(crate) fn account_using(self, server: &Server) -> Option<AccountId> {
        let uses = |settings: &ServerSettings| {
            Server::of(settings).iter().any(|used| {
                used.endpoint.port == server.endpoint.port
                    && used
                        .endpoint
                        .host
                        .eq_ignore_ascii_case(&server.endpoint.host)
            })
        };
        self.network.with_untracked(|network| {
            let routed = |id: AccountId| {
                network
                    .as_ref()
                    .is_some_and(|network| network.accounts.iter().any(|own| own.account == id))
            };
            self.accounts.with_untracked(|accounts| {
                accounts
                    .iter()
                    .filter(|account| account.settings.as_ref().is_some_and(uses))
                    .map(|account| account.id)
                    .max_by_key(|id| routed(*id))
            })
        })
    }

    /// Whether the account has its servers, so that there is mail to sync.
    pub(crate) fn is_set_up(self, id: AccountId) -> bool {
        self.accounts.with_untracked(|accounts| {
            accounts
                .iter()
                .any(|account| account.id == id && account.settings.is_some())
        })
    }

    /// The certificates `server` presents, its own first, without trusting
    /// them; reached by the route of `account`, or the app's without one.
    pub(crate) async fn server_certificates(
        self,
        server: Server,
        account: Option<AccountId>,
    ) -> Result<Vec<CertificateInfo>, Message> {
        let Server { protocol, endpoint } = server;
        match self
            .request(Query::ServerCertificate {
                protocol,
                endpoint,
                account,
            })
            .await?
        {
            Response::ServerCertificate(chain) => Ok(chain),
            _ => Err(unexpected("server certificate")),
        }
    }

    /// Trusts one certificate, or every certificate of one key, for a
    /// server; `sha256` is of what `kind` names.
    pub(crate) async fn trust_server(
        self,
        host: String,
        port: u16,
        kind: PinKind,
        sha256: String,
    ) -> Result<(), Message> {
        self.send(match kind {
            PinKind::Certificate => Command::PinCertificate { host, port, sha256 },
            PinKind::PublicKey => Command::PinPublicKey { host, port, sha256 },
        })
        .await
    }

    /// Takes back one of several certificates or keys trusted for a server.
    pub(crate) async fn distrust_pin(
        self,
        host: String,
        port: u16,
        sha256: String,
    ) -> Result<(), Message> {
        self.send(Command::RemovePin { host, port, sha256 })
            .await
            .map_err(already_removed)
    }

    /// Takes back everything trusted for a server.
    pub(crate) async fn distrust_server(self, host: String, port: u16) -> Result<(), Message> {
        self.send(Command::UnpinCertificate { host, port })
            .await
            .map_err(already_removed)
    }

    /// The authorities in `pem`, for a person to judge before
    /// [`Self::trust_authorities`].
    pub(crate) fn read_authorities(self, pem: &str) -> Result<Vec<CertificateInfo>, Message> {
        crate::backend::read_certificates(pem).map_err(|error| {
            log::info!("a certificate cannot be added: {error}");
            Message::Label("network.authority.unreadable")
        })
    }

    pub(crate) async fn trust_authorities(self, pem: String) -> Result<(), Message> {
        self.send(Command::AddTrustedCertificate { pem }).await
    }

    pub(crate) async fn distrust_authority(self, sha256: String) -> Result<(), Message> {
        self.send(Command::RemoveTrustedCertificate { sha256 })
            .await
            .map_err(already_removed)
    }

    /// The changes no server has accepted yet (tracked).
    pub(crate) fn pending_operations(self) -> Vec<PendingOperation> {
        self.pending_operations.get()
    }

    /// How many queued changes failed at least once (tracked).
    pub(super) fn refused_operations(self) -> usize {
        self.pending_operations.with(|operations| {
            operations
                .iter()
                .filter(|operation| operation.attempts > 0)
                .count()
        })
    }

    /// The folder a queued change is about, while it is here (tracked).
    pub(crate) fn operation_folder(self, operation: &PendingOperation) -> Option<Mailbox> {
        let id = operation.mailbox?;
        self.mailboxes
            .with(|folders| folders.iter().find(|folder| folder.id == id).cloned())
    }

    /// Gives up a queued change that failed.
    pub(crate) async fn discard_operation(self, id: OperationId) -> Result<(), Message> {
        self.send(Command::DiscardOperation { id })
            .await
            .map_err(|message| match message {
                Message::Conflict => Message::Label("tasks.change.still_sending"),
                Message::NotFound => Message::Label("tasks.change.gone"),
                message => message,
            })
    }
}

/// The shared texts for a missing thing speak of accounts.
fn already_removed(message: Message) -> Message {
    match message {
        Message::NotFound => Message::Label("network.certificates.gone"),
        message => message,
    }
}

fn unexpected(what: &str) -> Message {
    Message::Internal(format!("unexpected {what} response"))
}

#[cfg(test)]
mod system_proxy_tests;

#[cfg(test)]
mod tests {
    use fluxmail_proto::{Auth, ImapSettings, JmapSettings};

    use super::*;

    fn endpoint(host: &str, port: u16, security: Security) -> Endpoint {
        Endpoint {
            host: host.to_owned(),
            port,
            security,
        }
    }

    #[test]
    fn a_refusal_names_its_certificate() {
        let digest = "ab".repeat(32);
        let check = CertificateCheck::refused(&format!(
            "the server's certificate is not trusted (SHA-256 {digest}): unknown issuer"
        ));
        assert_eq!(check.refused, Some("AB".repeat(32)));
        assert_eq!(CertificateCheck::refused("no digest").refused, None);
    }

    #[test]
    fn only_servers_that_present_a_certificate_are_offered() {
        let imap = ServerSettings::Imap(ImapSettings {
            incoming: endpoint("imap.example.com", 143, Security::Plain),
            outgoing: endpoint("smtp.example.com", 587, Security::StartTls),
            username: "ada".to_owned(),
            auth: Auth::Password,
            sieve: Some(endpoint("sieve.example.com", 4190, Security::StartTls)),
        });
        let hosts: Vec<_> = Server::of(&imap)
            .into_iter()
            .map(|server| (server.protocol, server.endpoint.host))
            .collect();
        assert_eq!(
            hosts,
            [
                (ServerProtocol::Smtp, "smtp.example.com".to_owned()),
                (ServerProtocol::ManageSieve, "sieve.example.com".to_owned()),
            ]
        );
    }

    #[test]
    fn a_jmap_server_is_its_session_urls_host_and_port() {
        let at = |session_url: &str| {
            Server::of(&ServerSettings::Jmap(JmapSettings {
                session_url: session_url.to_owned(),
                username: "ada".to_owned(),
                auth: Auth::Token,
                account_id: None,
            }))
        };
        assert_eq!(
            at("https://api.example.com/jmap/session"),
            [Server::https("api.example.com", 443)]
        );
        assert_eq!(
            at("https://[::1]:8443/session"),
            [Server::https("::1", 8443)]
        );
    }
}
