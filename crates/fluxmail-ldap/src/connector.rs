use std::collections::HashSet;
use std::io::Write;
use std::net::TcpStream;
use std::time::Duration;

use fluxmail_engine::{
    DirectoryAuth, DirectoryConnector, DirectoryQuery, DirectoryRecord, RemoteError,
};
use fluxmail_net::{ClientIdentity, Network, Timeouts, Transport};
use fluxmail_proto::{Directory, Security};

use crate::ber::read_message;
use crate::error::{
    from_connect, from_io, from_result, invalid_input, no_connection, protocol, rejected,
};
use crate::filter::{self, Filter};
use crate::message::{
    Entry, LdapResult, Message, Operation, Page, REFERRAL, SIZE_LIMIT_EXCEEDED, SUCCESS, Scope,
    Search, bind_request, decode, external_bind_request, search_request, start_tls_request,
    unbind_request,
};
use crate::record::{record, requested};
use crate::reference::{self, Route, Target};

/// Entries a search for one address may return: a person has a few
/// entries at most.
const ADDRESS_LIMIT: u32 = 20;
/// Entries a search for text may return.
const TEXT_LIMIT: u32 = 50;
/// The filter of a search for one address: `%s` is the address.
const ADDRESS_FILTER: &str = "(mail=%s)";
/// The filter of a search for text: `%s` is the text.
const TEXT_FILTER: &str = "(|(cn=*%s*)(displayName=*%s*)(mail=*%s*))";
/// Seconds the directory may search.
const TIME_LIMIT: u32 = 15;
/// Entries one page of a paged search holds at most.
const PAGE_SIZE: usize = 250;
/// Referrals a search follows from the one before it, at most: a referral
/// to a referral to a referral.
const MAX_HOPS: u8 = 3;
/// Referrals one search follows in all, however many a server lists.
const MAX_FOLLOWED: usize = 10;
/// How long the filter of a referral may be.
const MAX_REFERRAL_FILTER: usize = 1024;
/// URLs kept of those one search is referred to, over all its pages: far
/// more than are followed, and than a directory has partitions to name.
const MAX_LISTED: usize = 100;
/// Bytes those URLs may hold together.
const MAX_LISTED_BYTES: usize = 64 * 1024;

/// Searches LDAP directories (RFC 4511): over TLS from the first byte
/// (LDAPS), upgraded with the StartTLS operation, or, when the person
/// configured it by hand, unencrypted. The proxy, the trusted certificate
/// authorities and the pins are those of the [`Network`] it is given.
///
/// Timeouts: 10 seconds to resolve the directory's name, 15 seconds to
/// connect to each of its addresses, 30 seconds for any single read or
/// write. Change the last two with [`with_timeouts`](Self::with_timeouts).
#[derive(Debug)]
pub struct LdapConnector {
    network: Network,
    timeouts: Timeouts,
}

impl LdapConnector {
    pub fn new(network: Network) -> Self {
        Self {
            network,
            timeouts: Timeouts::default(),
        }
    }

    /// Replaces the timeouts: `connect` bounds each connection attempt,
    /// `io` each single read or write.
    #[must_use]
    pub fn with_timeouts(mut self, connect: Duration, io: Duration) -> Self {
        self.timeouts = self.timeouts.with(connect, io);
        self
    }

    /// Connects to `target` and binds as the plan says. A failed bind is
    /// unbound before the connection goes.
    fn connect(&self, target: &Target, plan: &Plan<'_>) -> Result<Connection, RemoteError> {
        let tcp = self
            .network
            .connect(&target.host, target.port, self.timeouts)
            .map_err(from_connect)?;
        let mut connection = self.open(target, plan.identity.as_ref(), tcp)?;
        if let Err(error) = connection.bind(&plan.bind) {
            connection.close();
            return Err(error);
        }
        Ok(connection)
    }

    fn open(
        &self,
        target: &Target,
        identity: Option<&ClientIdentity>,
        tcp: TcpStream,
    ) -> Result<Connection, RemoteError> {
        let tls = || {
            self.network
                .tls(&target.host, target.port, identity)
                .map_err(from_connect)
        };
        match target.security {
            Security::Tls => {
                let mut transport =
                    Transport::tls(&tls()?, &target.host, tcp).map_err(from_connect)?;
                transport.handshake().map_err(|error| from_io(&error))?;
                Ok(Connection::new(transport))
            }
            Security::StartTls => {
                let mut connection = Connection::new(Transport::plain(tcp));
                let id = connection.send(start_tls_request)?;
                let result = connection.result(id, |operation| match operation {
                    Operation::Extended(result) => Some(result),
                    _ => None,
                })?;
                if result.code != SUCCESS {
                    return Err(from_result("StartTLS", &result));
                }
                connection
                    .transport
                    .start_tls(&tls()?, &target.host)
                    .map_err(from_connect)?;
                connection
                    .transport
                    .handshake()
                    .map_err(|error| from_io(&error))?;
                Ok(connection)
            }
            // Only a person's own configuration gets here: nothing
            // encrypts the connection.
            Security::Plain => Ok(Connection::new(Transport::plain(tcp))),
        }
    }
}

impl DirectoryConnector for LdapConnector {
    fn search(
        &self,
        directory: &Directory,
        auth: DirectoryAuth<'_>,
        query: &DirectoryQuery<'_>,
    ) -> Result<Vec<DirectoryRecord>, RemoteError> {
        let bind = match (auth, &directory.bind_dn) {
            (DirectoryAuth::Anonymous, None) => Bind::Anonymous,
            (DirectoryAuth::Anonymous, Some(_)) => {
                return Err(rejected("the directory's bind password is not stored"));
            }
            (DirectoryAuth::Password(password), Some(dn)) => Bind::Simple { dn, password },
            (DirectoryAuth::Password(_), None) => {
                return Err(rejected("the directory has no bind DN to use the password"));
            }
            (DirectoryAuth::Certificate(_), _) => Bind::External,
        };
        if directory.security == Security::Plain {
            match bind {
                Bind::Anonymous => {}
                Bind::Simple { .. } => {
                    return Err(rejected(
                        "not sending a password over an unencrypted connection",
                    ));
                }
                Bind::External => {
                    return Err(rejected(
                        "not offering a client certificate over an unencrypted connection",
                    ));
                }
            }
        }
        let (default_filter, value, default_limit) = match query {
            DirectoryQuery::Address(address) => (ADDRESS_FILTER, *address, ADDRESS_LIMIT),
            DirectoryQuery::Text(wanted) => {
                let text = wanted.trim();
                if text.is_empty() {
                    return Ok(Vec::new());
                }
                (TEXT_FILTER, text, TEXT_LIMIT)
            }
        };
        let template = directory.search.filter.as_deref().unwrap_or(default_filter);
        let filter = filter::from_template(template, value).map_err(|error| {
            invalid_input(format!(
                "the directory's search filter is not usable: {error}"
            ))
        })?;
        let identity = match auth {
            DirectoryAuth::Certificate(certificate) => Some(
                ClientIdentity::from_parts(certificate.certificates, certificate.private_key)
                    .map_err(from_connect)?,
            ),
            DirectoryAuth::Anonymous | DirectoryAuth::Password(_) => None,
        };
        let limit = directory.search.result_limit.unwrap_or(default_limit);
        let plan = Plan {
            directory,
            bind,
            identity,
            attributes: requested(&directory.search.attributes),
            limit: usize::try_from(limit).unwrap_or(usize::MAX),
        };

        let target = Target::of(directory);
        let task = Task {
            base: directory.base_dn.clone(),
            scope: Scope::Sub,
            filter,
        };
        let mut connection = self.connect(&target, &plan)?;
        let mut run = Run {
            connector: self,
            plan: &plan,
            entries: Vec::new(),
            visited: HashSet::new(),
            followed: 0,
        };
        run.visit(&target, &task);
        let outcome = run.search_from(&mut connection, &target, &task, 0);
        connection.close();
        outcome?;
        Ok(run
            .entries
            .into_iter()
            .map(|entry| record(entry, &directory.search.attributes))
            .collect())
    }
}

/// How a connection signs in.
enum Bind<'a> {
    Anonymous,
    /// A simple bind with the directory's bind DN.
    Simple {
        dn: &'a str,
        password: &'a str,
    },
    /// SASL `EXTERNAL`: the client certificate of the TLS connection.
    External,
}

/// What every search of one call has in common.
struct Plan<'a> {
    directory: &'a Directory,
    bind: Bind<'a>,
    /// The certificate offered in every TLS handshake of the call, for
    /// `EXTERNAL`.
    identity: Option<ClientIdentity>,
    attributes: Vec<String>,
    /// Entries the call returns at most, in all searches together.
    limit: usize,
}

/// One search: where it starts and what it looks for.
struct Task {
    base: String,
    scope: Scope,
    filter: Filter,
}

/// A search that was made, by where, from which entry, how deep and for
/// what: asking for the same twice is a referral that goes in a circle.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Visit {
    host: String,
    port: u16,
    base: String,
    scope: Scope,
    filter: Vec<u8>,
}

/// A search and the referrals it follows.
struct Run<'a> {
    connector: &'a LdapConnector,
    plan: &'a Plan<'a>,
    entries: Vec<Entry>,
    visited: HashSet<Visit>,
    /// Referrals followed so far.
    followed: usize,
}

impl Run<'_> {
    /// Notes the search on `target`, and tells whether it is new.
    fn visit(&mut self, target: &Target, task: &Task) -> bool {
        self.visited.insert(Visit {
            host: target.host.to_ascii_lowercase(),
            port: target.port,
            base: task.base.to_lowercase(),
            scope: task.scope,
            filter: task.filter.encode(),
        })
    }

    /// Searches on `connection`, which is bound and goes to `here`, and
    /// follows the referrals the search ends with, `depth` hops from the
    /// directory. What the first search fails with is the call's failure;
    /// a referral that cannot be followed is logged and skipped, since what
    /// was found stands.
    fn search_from(
        &mut self,
        connection: &mut Connection,
        here: &Target,
        task: &Task,
        depth: u8,
    ) -> Result<(), RemoteError> {
        let referrals = connection.search(self.plan, task, &mut self.entries)?;
        if referrals.is_empty() {
            return Ok(());
        }
        if depth >= MAX_HOPS {
            log::info!(
                "not following {} referrals from {}: too many hops",
                referrals.len(),
                here.host
            );
            return Ok(());
        }
        for url in referrals {
            if self.entries.len() >= self.plan.limit || self.followed >= MAX_FOLLOWED {
                break;
            }
            if let Err(error) = self.follow(connection, here, task, &url, depth.saturating_add(1)) {
                log::warn!("the referral to {url} failed: {error}");
            }
        }
        Ok(())
    }

    /// Follows the referral `url` that the search `from` on `here` ended
    /// with, if the route says it may be.
    fn follow(
        &mut self,
        connection: &mut Connection,
        here: &Target,
        from: &Task,
        url: &str,
        depth: u8,
    ) -> Result<(), RemoteError> {
        let Some(reference) = reference::parse(url) else {
            log::warn!("not following the referral to {url}: it is not an LDAP URL");
            return Ok(());
        };
        let route = reference::route(
            self.plan.directory,
            here,
            &reference,
            matches!(self.plan.bind, Bind::Anonymous),
        );
        let target = match route {
            Route::Skip(why) => {
                log::info!("not following the referral to {url}: {why}");
                return Ok(());
            }
            Route::Reuse => here.clone(),
            Route::Connect(target) => target,
        };
        let filter = match &reference.filter {
            None => from.filter.clone(),
            Some(text) if text.len() > MAX_REFERRAL_FILTER => {
                log::warn!("not following the referral to {url}: its filter is too long");
                return Ok(());
            }
            Some(text) => match filter::parse(text) {
                Ok(filter) => filter,
                Err(error) => {
                    log::warn!("not following the referral to {url}: its filter {error}");
                    return Ok(());
                }
            },
        };
        let task = Task {
            base: reference.base.unwrap_or_else(|| from.base.clone()),
            scope: reference.scope.unwrap_or(from.scope),
            filter,
        };
        if !self.visit(&target, &task) {
            return Ok(());
        }
        self.followed = self.followed.saturating_add(1);
        if target == *here {
            return self.search_from(connection, here, &task, depth);
        }
        let mut other = self.connector.connect(&target, self.plan)?;
        let outcome = self.search_from(&mut other, &target, &task, depth);
        other.close();
        outcome
    }
}

/// One connection to a directory, and the message ids it has used.
struct Connection {
    transport: Transport,
    last_id: u32,
}

impl Connection {
    fn new(transport: Transport) -> Self {
        Self {
            transport,
            last_id: 0,
        }
    }

    /// Sends the request `build` makes for the next message id, and returns
    /// that id.
    fn send(&mut self, build: impl FnOnce(u32) -> Vec<u8>) -> Result<u32, RemoteError> {
        self.last_id = self.last_id.saturating_add(1);
        let id = self.last_id;
        self.transport
            .write_all(&build(id))
            .and_then(|()| self.transport.flush())
            .map_err(|error| from_io(&error))?;
        Ok(id)
    }

    fn receive(&mut self) -> Result<Message, RemoteError> {
        let content = read_message(&mut self.transport).map_err(|error| from_io(&error))?;
        let message = decode(&content).map_err(|error| protocol(error.to_string()))?;
        // The notice of disconnection (RFC 4511 section 4.4.1) is the only
        // message a server sends with id 0.
        if message.id == 0 {
            return Err(no_connection(match message.operation {
                Operation::Extended(result) if !result.diagnostic.is_empty() => {
                    format!(
                        "the directory is closing the connection: {}",
                        result.diagnostic
                    )
                }
                _ => "the directory is closing the connection".to_owned(),
            }));
        }
        Ok(message)
    }

    /// Reads the answer to request `id`, which must be the kind of message
    /// `pick` recognizes.
    fn result(
        &mut self,
        id: u32,
        pick: impl Fn(Operation) -> Option<LdapResult>,
    ) -> Result<LdapResult, RemoteError> {
        let message = self.receive()?;
        if message.id != i64::from(id) {
            return Err(protocol(
                "the directory answered a request that was not made",
            ));
        }
        pick(message.operation)
            .ok_or_else(|| protocol("the directory answered with the wrong kind of message"))
    }

    /// Signs in as `bind` says.
    fn bind(&mut self, bind: &Bind<'_>) -> Result<(), RemoteError> {
        let id = self.send(|id| match bind {
            Bind::Anonymous => bind_request(id, "", ""),
            Bind::Simple { dn, password } => bind_request(id, dn, password),
            Bind::External => external_bind_request(id),
        })?;
        let bound = self.result(id, |operation| match operation {
            Operation::Bind(result) => Some(result),
            _ => None,
        })?;
        if bound.code != SUCCESS {
            return Err(from_result("the bind", &bound));
        }
        Ok(())
    }

    /// Runs `task`, a page at a time (RFC 2696) until the server has no
    /// more or `entries` holds the plan's limit, and adds what it finds to
    /// `entries`. Returns the URLs the server referred the search to. A
    /// server that does not know the paging control sends everything in one
    /// answer, which ends the loop the same way.
    fn search(
        &mut self,
        plan: &Plan<'_>,
        task: &Task,
        entries: &mut Vec<Entry>,
    ) -> Result<Vec<String>, RemoteError> {
        // The same in every page's request: the size limit counts all pages.
        let size_limit =
            u32::try_from(plan.limit.saturating_sub(entries.len())).unwrap_or(u32::MAX);
        let mut cookie = Vec::new();
        let mut referrals = Referrals::default();
        loop {
            let remaining = plan.limit.saturating_sub(entries.len());
            if remaining == 0 {
                break;
            }
            let size = u32::try_from(remaining.min(PAGE_SIZE)).unwrap_or(u32::MAX);
            let id = self.send(|id| {
                search_request(
                    id,
                    &Search {
                        base: &task.base,
                        scope: task.scope,
                        filter: &task.filter,
                        attributes: &plan.attributes,
                        size_limit,
                        time_limit: TIME_LIMIT,
                        page: Some(Page {
                            size,
                            cookie: &cookie,
                        }),
                    },
                )
            })?;
            let before = entries.len();
            let (mut result, next) = self.collect(id, plan.limit, entries, &mut referrals)?;
            referrals.add(std::mem::take(&mut result.referrals));
            match result.code {
                SUCCESS => {}
                SIZE_LIMIT_EXCEEDED | REFERRAL => break,
                _ => return Err(from_result("the search", &result)),
            }
            // More pages only while the server hands out a cookie and the
            // last page brought something.
            match next {
                Some(next) if entries.len() > before => cookie = next,
                _ => break,
            }
        }
        Ok(referrals.urls)
    }

    /// Reads the answers to search `id` up to its result: entries go to
    /// `entries` (up to `limit`), continuation references to `referrals`.
    /// Returns the result and the cookie of the next page, if any.
    fn collect(
        &mut self,
        id: u32,
        limit: usize,
        entries: &mut Vec<Entry>,
        referrals: &mut Referrals,
    ) -> Result<(LdapResult, Option<Vec<u8>>), RemoteError> {
        loop {
            let message = self.receive()?;
            if message.id != i64::from(id) {
                return Err(protocol(
                    "the directory answered a request that was not made",
                ));
            }
            let next = message.next_page();
            match message.operation {
                Operation::Entry(entry) => {
                    if entries.len() < limit {
                        entries.push(entry);
                    }
                }
                Operation::Reference(urls) => referrals.add(urls),
                Operation::Done(result) => return Ok((result, next)),
                _ => {
                    return Err(protocol(
                        "the directory answered a search with another operation",
                    ));
                }
            }
        }
    }

    /// Unbinds and closes. The connection is being discarded, so failures
    /// are ignored.
    fn close(&mut self) {
        drop(self.send(unbind_request));
        self.transport.close();
    }
}

/// The referrals of one search, of which a server may send any number: those
/// past the limits are dropped, and what the search found stands.
#[derive(Default)]
struct Referrals {
    urls: Vec<String>,
    bytes: usize,
    dropped: bool,
}

impl Referrals {
    fn add(&mut self, urls: Vec<String>) {
        for url in urls {
            let bytes = self.bytes.saturating_add(url.len());
            if self.urls.len() >= MAX_LISTED || bytes > MAX_LISTED_BYTES {
                if !self.dropped {
                    log::warn!("the directory refers the search to too many places; some are left");
                    self.dropped = true;
                }
                continue;
            }
            self.bytes = bytes;
            self.urls.push(url);
        }
    }
}
