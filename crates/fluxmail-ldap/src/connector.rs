use std::io::Write;
use std::net::TcpStream;
use std::time::Duration;

use fluxmail_engine::{DirectoryConnector, DirectoryQuery, DirectoryRecord, RemoteError};
use fluxmail_net::{Network, Timeouts, Transport};
use fluxmail_proto::{Directory, Security};

use crate::ber::read_message;
use crate::error::{from_connect, from_io, from_result, no_connection, protocol, rejected};
use crate::message::{
    Entry, Filter, LdapResult, Message, Operation, SIZE_LIMIT_EXCEEDED, SUCCESS, Search, bind_request,
    decode, search_request, start_tls_request, unbind_request,
};
use crate::record::{ATTRIBUTES, record};

/// Entries a search for one address may return: a person has a few
/// entries at most.
const ADDRESS_LIMIT: u32 = 20;
/// Entries a search for text may return.
const TEXT_LIMIT: u32 = 50;
/// Seconds the directory may search.
const TIME_LIMIT: u32 = 15;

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

    fn open(&self, directory: &Directory, tcp: TcpStream) -> Result<Connection, RemoteError> {
        let tls = || {
            self.network
                .tls(&directory.host, directory.port, None)
                .map_err(from_connect)
        };
        match directory.security {
            Security::Tls => {
                let mut transport =
                    Transport::tls(&tls()?, &directory.host, tcp).map_err(from_connect)?;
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
                    .start_tls(&tls()?, &directory.host)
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
        password: Option<&str>,
        query: &DirectoryQuery<'_>,
    ) -> Result<Vec<DirectoryRecord>, RemoteError> {
        let login = match (&directory.bind_dn, password) {
            (None, _) => None,
            (Some(_), _) if directory.security == Security::Plain => {
                return Err(rejected(
                    "not sending a password over an unencrypted connection",
                ));
            }
            (Some(dn), Some(password)) => Some((dn.as_str(), password)),
            (Some(_), None) => {
                return Err(rejected("the directory's bind password is not stored"));
            }
        };
        let (filter, size_limit) = match query {
            DirectoryQuery::Address(address) => (Filter::Equals("mail", address), ADDRESS_LIMIT),
            DirectoryQuery::Text(wanted) => {
                let text = wanted.trim();
                if text.is_empty() {
                    return Ok(Vec::new());
                }
                (
                    Filter::Or(vec![
                        Filter::Contains("cn", text),
                        Filter::Contains("displayName", text),
                        Filter::Contains("mail", text),
                    ]),
                    TEXT_LIMIT,
                )
            }
        };

        let tcp = self
            .network
            .connect(&directory.host, directory.port, self.timeouts)
            .map_err(from_connect)?;
        let mut connection = self.open(directory, tcp)?;
        let outcome = connection.bind_and_search(
            login,
            &Search {
                base: &directory.base_dn,
                filter: &filter,
                attributes: &ATTRIBUTES,
                size_limit,
                time_limit: TIME_LIMIT,
            },
        );
        connection.close();
        Ok(outcome?.into_iter().map(record).collect())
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
                    format!("the directory is closing the connection: {}", result.diagnostic)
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
            return Err(protocol("the directory answered a request that was not made"));
        }
        pick(message.operation)
            .ok_or_else(|| protocol("the directory answered with the wrong kind of message"))
    }

    /// Binds as `login` (anonymously without one), then searches.
    fn bind_and_search(
        &mut self,
        login: Option<(&str, &str)>,
        search: &Search<'_>,
    ) -> Result<Vec<Entry>, RemoteError> {
        let (name, secret) = login.unwrap_or(("", ""));
        let id = self.send(|id| bind_request(id, name, secret))?;
        let bound = self.result(id, |operation| match operation {
            Operation::Bind(result) => Some(result),
            _ => None,
        })?;
        if bound.code != SUCCESS {
            return Err(from_result("the bind", &bound));
        }
        self.search(search)
    }

    /// Runs a search and collects its entries, up to the size limit it set.
    fn search(&mut self, search: &Search<'_>) -> Result<Vec<Entry>, RemoteError> {
        let id = self.send(|id| search_request(id, search))?;
        let limit = usize::try_from(search.size_limit).unwrap_or(usize::MAX);
        let mut entries = Vec::new();
        loop {
            let message = self.receive()?;
            if message.id != i64::from(id) {
                return Err(protocol("the directory answered a request that was not made"));
            }
            match message.operation {
                Operation::Entry(entry) => {
                    if entries.len() < limit {
                        entries.push(entry);
                    }
                }
                Operation::Reference => {}
                Operation::Done(result) => {
                    return match result.code {
                        SUCCESS | SIZE_LIMIT_EXCEEDED => Ok(entries),
                        _ => Err(from_result("the search", &result)),
                    };
                }
                _ => return Err(protocol("the directory answered a search with another operation")),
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
