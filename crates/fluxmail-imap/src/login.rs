//! Opening a session: greeting, capabilities, authentication.

use std::fmt;
use std::sync::Arc;

use fluxmail_engine::{BearerMechanism, RemoteError, SessionFeatures, sasl};
use fluxmail_net::Transport;

use crate::client::{Answer, Client};
use crate::command::Command;
use crate::error::{no_connection, protocol, refusal, refused_login, rejected};
use crate::response::{self, Code, Response};
use crate::session::ImapSession;
use crate::transport::{Link, Wire};

/// What proves the account's identity.
#[derive(Clone, Copy)]
enum Secret<'a> {
    Password(&'a str),
    /// An OAuth 2.0 access token, with the server's address for
    /// OAUTHBEARER (RFC 7628), which names it.
    Bearer {
        token: &'a str,
        host: &'a str,
        port: u16,
        /// The mechanisms to try, in order.
        mechanisms: &'static [BearerMechanism],
    },
    /// The TLS client certificate of the handshake, named by SASL
    /// `EXTERNAL`.
    Certificate,
}

/// The account's login name and what proves it.
#[derive(Clone, Copy)]
pub(crate) struct Credentials<'a> {
    username: &'a str,
    secret: Secret<'a>,
    /// Where a SCRAM client nonce comes from.
    nonce: sasl::Nonce<'a>,
}

impl fmt::Debug for Credentials<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

/// Characters that cannot travel in a SASL message of this crate: NUL
/// separates the fields of `PLAIN`, so one inside a field would let the
/// name pass as another identity; a line break would end the command; the
/// control-A of XOAUTH2 and OAUTHBEARER separates their fields.
fn unsafe_character(c: char) -> bool {
    matches!(c, '\0' | '\r' | '\n' | '\u{1}')
}

impl<'a> Credentials<'a> {
    /// A name and password. Refuses ones that cannot be sent as they are.
    pub(crate) fn new(username: &'a str, password: &'a str) -> Result<Self, RemoteError> {
        if username.contains(unsafe_character) || password.contains(unsafe_character) {
            return Err(rejected(
                "the user name or password contains a NUL or line break character",
            ));
        }
        Ok(Self {
            username,
            secret: Secret::Password(password),
            nonce: sasl::Nonce::Random,
        })
    }

    /// The same credentials with a fixed SCRAM nonce, for the exchanges of
    /// an RFC's examples.
    #[cfg(test)]
    pub(crate) fn with_nonce(mut self, nonce: &'a str) -> Self {
        self.nonce = sasl::Nonce::Fixed(nonce);
        self
    }

    /// The certificate the TLS handshake presented proves the identity: no
    /// name or secret is sent.
    pub(crate) fn certificate() -> Self {
        Self {
            username: "",
            secret: Secret::Certificate,
            nonce: sasl::Nonce::Random,
        }
    }

    /// The name the login uses; empty for a client certificate.
    pub(crate) fn username(&self) -> &str {
        self.username
    }

    /// A name and an OAuth 2.0 access token for the server at `host:port`.
    pub(crate) fn bearer(
        username: &'a str,
        token: &'a str,
        host: &'a str,
        port: u16,
    ) -> Result<Self, RemoteError> {
        if username.contains(unsafe_character) || token.contains(unsafe_character) {
            return Err(rejected(
                "the user name or access token contains a NUL, control-A or line break character",
            ));
        }
        Ok(Self {
            username,
            secret: Secret::Bearer {
                token,
                host,
                port,
                mechanisms: BearerMechanism::OAUTHBEARER_FIRST,
            },
            nonce: sasl::Nonce::Random,
        })
    }

    /// The same credentials, if they carry an access token, trying
    /// `mechanisms` for it in that order instead of `OAUTHBEARER` first.
    pub(crate) fn with_mechanisms(mut self, order: &'static [BearerMechanism]) -> Self {
        if let Secret::Bearer { mechanisms, .. } = &mut self.secret {
            *mechanisms = order;
        }
        self
    }
}

/// What a server offers, as it announces it (`CAPABILITY`).
#[derive(Debug, Clone, Default)]
pub(crate) struct Capabilities {
    /// Uppercase, as parsed.
    names: Vec<String>,
}

impl Capabilities {
    pub(crate) fn new(names: Vec<String>) -> Self {
        Self { names }
    }

    /// Whether the server advertises the capability `name` (`IDLE`,
    /// `AUTH=PLAIN`), in any case.
    pub(crate) fn has(&self, name: &str) -> bool {
        self.names
            .iter()
            .any(|have| have.eq_ignore_ascii_case(name))
    }

    /// The number a capability of the form `name=number` carries
    /// (`APPENDLIMIT=35651584`), in any case.
    pub(crate) fn number(&self, name: &str) -> Option<u64> {
        self.names.iter().find_map(|have| {
            let (head, value) = have.split_once('=')?;
            head.eq_ignore_ascii_case(name)
                .then(|| value.parse().ok())?
        })
    }

    /// Whether the server offers the SASL mechanism `mechanism`.
    fn auth(&self, mechanism: &str) -> bool {
        self.names.iter().any(|have| {
            have.strip_prefix("AUTH=")
                .is_some_and(|offered| offered.eq_ignore_ascii_case(mechanism))
        })
    }

    /// The extensions the session can use. `compress`, `qresync`,
    /// `utf8_accept` and `uidonly` are only offered here: the session turns
    /// them on, and sets them when it did.
    pub(crate) fn features(&self) -> SessionFeatures {
        let qresync = self.has("QRESYNC");
        SessionFeatures {
            condstore: self.has("CONDSTORE") || qresync,
            idle: self.has("IDLE"),
            uid_move: self.has("MOVE"),
            uidplus: self.has("UIDPLUS"),
            qresync: false,
            esearch: self.has("ESEARCH"),
            list_extended: self.has("LIST-EXTENDED"),
            list_status: self.has("LIST-STATUS"),
            special_use: self.has("SPECIAL-USE"),
            namespace: self.has("NAMESPACE"),
            compress: false,
            notify: self.has("NOTIFY"),
            quota: self.has("QUOTA"),
            utf8_accept: false,
            binary: self.has("BINARY"),
            gmail: self.has("X-GM-EXT-1"),
            literal_plus: self.has("LITERAL+"),
            literal_minus: self.has("LITERAL-") || self.has("LITERAL+"),
            unselect: self.has("UNSELECT"),
            status_size: self.has("STATUS=SIZE"),
            max_upload: self.number("APPENDLIMIT"),
            multiappend: self.has("MULTIAPPEND"),
            replace: self.has("REPLACE"),
            preview: self.has("PREVIEW"),
            objectid: self.has("OBJECTID"),
            partial: self.has("PARTIAL"),
            searchres: self.has("SEARCHRES"),
            sort: self.has("SORT"),
            acl: self.has("ACL"),
            acl_rfc2086: self.has("ACL")
                && !self.names.iter().any(|have| {
                    have.split_once('=')
                        .is_some_and(|(head, _)| head.eq_ignore_ascii_case("RIGHTS"))
                }),
            thread: self.has("THREAD=REFERENCES"),
            esort: self.has("ESORT"),
            context_sort: self.has("CONTEXT=SORT"),
            catenate: self.has("CATENATE"),
            urlauth: self.has("URLAUTH"),
            savedate: self.has("SAVEDATE"),
            create_special_use: self.has("CREATE-SPECIAL-USE"),
            metadata: self.has("METADATA"),
            within: self.has("WITHIN"),
            fuzzy_search: self.has("SEARCH=FUZZY"),
            multisearch: self.has("MULTISEARCH"),
            uidonly: false,
            list_metadata: self.has("LIST-METADATA"),
            list_myrights: self.has("LIST-MYRIGHTS"),
        }
    }
}

/// The capabilities of a `CAPABILITY` command's answer.
pub(crate) fn capabilities(client: &mut Client) -> Result<Capabilities, RemoteError> {
    let answer = client.command(&Command::new("CAPABILITY"))?.ok()?;
    Ok(capabilities_in(&answer))
}

/// The capabilities an answer announced, from `* CAPABILITY` lines.
pub(crate) fn capabilities_in(answer: &Answer) -> Capabilities {
    let mut names = Vec::new();
    for line in &answer.untagged {
        if let Some(Response::Capability(announced)) = response::parse(line) {
            names.extend(announced);
        }
    }
    Capabilities::new(names)
}

/// What a greeting said besides that the server is ready.
#[derive(Debug)]
pub(crate) struct Greeting {
    /// `* PREAUTH`: the connection is logged in already (RFC 3501 section
    /// 7.1.4), by something outside the protocol such as the TLS client
    /// certificate or a local socket.
    pub(crate) preauth: bool,
    /// The capabilities the greeting announced (`[CAPABILITY ...]`).
    pub(crate) capabilities: Option<Capabilities>,
}

/// Reads the greeting of a fresh connection and logs in.
pub(crate) fn open(
    stream: Transport,
    credentials: Credentials<'_>,
) -> Result<ImapSession, RemoteError> {
    let (wire, link) = Wire::new(stream)?;
    let mut client = Client::new(wire);
    let greeting = client.read()?;
    let greeting = check_greeting(&String::from_utf8_lossy(&greeting))?;
    authenticate(client, link, credentials, greeting)
}

/// Logs in on a connection whose greeting was already consumed (the
/// plaintext part of STARTTLS read it). What that greeting announced is
/// void: the capabilities are asked again over the encrypted connection.
pub(crate) fn open_greeted(
    stream: Transport,
    credentials: Credentials<'_>,
) -> Result<ImapSession, RemoteError> {
    let (wire, link) = Wire::new(stream)?;
    let greeting = Greeting {
        preauth: false,
        capabilities: None,
    };
    authenticate(Client::new(wire), link, credentials, greeting)
}

/// Accepts a `* OK` or `* PREAUTH` greeting. `* BYE` means the server
/// turns the client away (too many connections, maintenance): retrying
/// later may work.
pub(crate) fn check_greeting(greeting: &str) -> Result<Greeting, RemoteError> {
    let line = greeting.trim_end();
    let mut words = line.splitn(3, ' ');
    let status = match (words.next(), words.next()) {
        (Some("*"), Some(status)) => status,
        _ => return Err(protocol(format!("unexpected greeting: {line}"))),
    };
    if status.eq_ignore_ascii_case("BYE") {
        return Err(no_connection(format!(
            "the server turned the client away: {line}"
        )));
    }
    let preauth = status.eq_ignore_ascii_case("PREAUTH");
    if !preauth && !status.eq_ignore_ascii_case("OK") {
        return Err(protocol(format!("unexpected greeting: {line}")));
    }
    let capabilities = match response::parse(line.as_bytes()) {
        Some(Response::State(completion)) => match completion.code {
            Some(Code::Capability(names)) => Some(Capabilities::new(names)),
            _ => None,
        },
        _ => None,
    };
    Ok(Greeting {
        preauth,
        capabilities,
    })
}

/// What the server accepts, and how the client proves itself with it.
enum Method {
    /// `AUTHENTICATE` with a mechanism and the SASL exchange that runs it.
    Sasl {
        mechanism: &'static str,
        exchange: sasl::Client,
    },
    Login,
}

/// For a password, the best mechanism the server offers (see
/// [`sasl::password_mechanisms`]), or the `LOGIN` command when nothing
/// better is on offer, unless the server forbids it. For a token:
/// `OAUTHBEARER` when offered, else `XOAUTH2`. For a certificate:
/// `EXTERNAL`.
fn method(
    capabilities: &Capabilities,
    credentials: &Credentials<'_>,
    encrypted: bool,
    binding: Option<sasl::ChannelBinding>,
) -> Result<Method, RemoteError> {
    match credentials.secret {
        Secret::Password(password) => {
            let protection = sasl::Protection {
                encrypted,
                channel_binding: binding.is_some(),
            };
            let mechanisms = sasl::password_mechanisms(|name| capabilities.auth(name), protection);
            let login_command = !capabilities.has("LOGINDISABLED");
            match mechanisms.first().copied() {
                // Under TLS the `LOGIN` command, which is as good as `PLAIN`
                // there, goes before the weakest mechanism.
                Some(mechanism)
                    if !(encrypted && mechanism == sasl::Mechanism::CramMd5 && login_command) =>
                {
                    Ok(Method::Sasl {
                        mechanism: mechanism.name(),
                        exchange: sasl::Client::password(
                            mechanism,
                            credentials.username,
                            password,
                            binding,
                            credentials.nonce,
                        )?,
                    })
                }
                _ if login_command => Ok(Method::Login),
                _ => Err(protocol(
                    "the server offers no way to log in with a password: \
no usable AUTH= mechanism, and LOGIN is disabled",
                )),
            }
        }
        Secret::Bearer {
            token,
            host,
            port,
            mechanisms,
        } => {
            let Some(mechanism) = mechanisms
                .iter()
                .copied()
                .find(|mechanism| capabilities.auth(mechanism.name()))
            else {
                return Err(protocol(match mechanisms {
                    [only] => format!(
                        "the server does not offer AUTH={}, so OAuth 2.0 sign-in is not possible",
                        only.name()
                    ),
                    _ => "the server offers neither AUTH=OAUTHBEARER nor AUTH=XOAUTH2, \
so OAuth 2.0 sign-in is not possible"
                        .to_owned(),
                }));
            };
            Ok(Method::Sasl {
                mechanism: mechanism.name(),
                exchange: match mechanism {
                    BearerMechanism::OAuthBearer => {
                        sasl::Client::oauthbearer(credentials.username, host, port, token)?
                    }
                    BearerMechanism::XOAuth2 => sasl::Client::xoauth2(credentials.username, token)?,
                },
            })
        }
        Secret::Certificate => {
            if capabilities.auth("EXTERNAL") {
                Ok(Method::Sasl {
                    mechanism: "EXTERNAL",
                    exchange: sasl::Client::external("")?,
                })
            } else {
                Err(protocol(
                    "the server does not offer AUTH=EXTERNAL, so signing in with a \
client certificate is not possible",
                ))
            }
        }
    }
}

/// Logs in, unless the greeting said the connection is logged in already
/// (`* PREAUTH`), which only an encrypted connection may say: on a clear
/// one anybody could have put the claim there. The capabilities the
/// greeting or the login's completion announced stand for a `CAPABILITY`
/// command; without them the session asks.
fn authenticate(
    mut client: Client,
    link: Arc<Link>,
    credentials: Credentials<'_>,
    greeting: Greeting,
) -> Result<ImapSession, RemoteError> {
    if greeting.preauth {
        if !client.protection().0 {
            return Err(protocol(
                "the server greets with PREAUTH on a connection that is not encrypted",
            ));
        }
        let mut session = ImapSession::new(client, link);
        session.introduce(greeting.capabilities)?;
        return Ok(session);
    }
    let capabilities = match greeting.capabilities {
        Some(capabilities) => capabilities,
        None => capabilities(&mut client)?,
    };
    // After the first command the handshake has run, so the binding exists.
    let (encrypted, binding) = client.protection();
    let mut exchange = None;
    let answer = match method(&capabilities, &credentials, encrypted, binding)? {
        Method::Sasl {
            mechanism,
            exchange: sasl_client,
        } => {
            let sasl_client = exchange.insert(sasl_client);
            client.authenticate(mechanism, sasl_client, capabilities.has("SASL-IR"))?
        }
        Method::Login => {
            let Secret::Password(password) = credentials.secret else {
                return Err(protocol("LOGIN takes a password"));
            };
            let command = Command::new("LOGIN")
                .string(credentials.username, false)?
                .string(password, false)?;
            client.command(&command)?
        }
    };
    if let Some(refused) = refusal(&answer.completion) {
        // `refused_login` tells a refusal of these credentials from a
        // server that cannot log anyone in right now; a command it did not
        // understand is the `refusal`.
        return Err(match answer.completion.status {
            response::Status::No | response::Status::Bad => refused_login(&answer.completion),
            _ => refused,
        });
    }
    // A server that says `OK` without having proved that it knows the
    // password (SCRAM) is not the account's server.
    if let Some(exchange) = exchange {
        exchange.finish()?;
    }

    // Capabilities may change with the login: the completion's own list
    // is the current one, else an untagged `CAPABILITY` sent with the
    // answer (Gmail's way); with neither the session asks again.
    let announced = match &answer.completion.code {
        Some(Code::Capability(names)) => Some(Capabilities::new(names.clone())),
        _ => Some(capabilities_in(&answer)).filter(|untagged| !untagged.names.is_empty()),
    };
    let mut session = ImapSession::new(client, link);
    session.introduce(announced)?;
    Ok(session)
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::RemoteErrorKind;

    use super::{Credentials, check_greeting};

    #[test]
    fn credentials_that_would_break_the_protocol_are_rejected() {
        for (username, password) in [
            ("a\0b", "pw"),
            ("alice", "p\0w"),
            ("alice", "pw\r\nA1 LOGOUT"),
            ("al\nice", "pw"),
        ] {
            let error = Credentials::new(username, password).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Rejected);
        }
        let error =
            Credentials::bearer("alice", "tok\u{1}en", "imap.example.org", 993).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Rejected);
    }

    #[test]
    fn debug_output_never_shows_the_secret() {
        let credentials = Credentials::new("alice", "hunter2").unwrap();
        assert!(!format!("{credentials:?}").contains("hunter2"));
        let credentials = Credentials::bearer("alice", "ya29.token", "h", 993).unwrap();
        assert!(!format!("{credentials:?}").contains("ya29"));
    }

    #[test]
    fn greetings() {
        assert!(check_greeting("* OK IMAP4rev1 ready\r\n").is_ok());
        assert!(check_greeting("* ok [CAPABILITY IMAP4rev1] hi\r\n").is_ok());
        assert!(check_greeting("* OK\r\n").is_ok());

        let busy = check_greeting("* BYE Too many connections\r\n").unwrap_err();
        assert_eq!(busy.kind, RemoteErrorKind::Unreachable);
        assert!(busy.message.contains("Too many connections"));

        for greeting in ["HTTP/1.1 400 Bad Request\r\n", ""] {
            let error = check_greeting(greeting).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol, "{greeting:?}");
        }
    }

    #[test]
    fn greetings_carry_preauth_and_capabilities() {
        let plain = check_greeting("* OK IMAP4rev1 ready\r\n").unwrap();
        assert!(!plain.preauth);
        assert!(plain.capabilities.is_none());

        let preauth =
            check_greeting("* PREAUTH [CAPABILITY IMAP4rev1 IDLE] logged in\r\n").unwrap();
        assert!(preauth.preauth);
        assert!(preauth.capabilities.unwrap().has("IDLE"));

        let announced = check_greeting("* OK [CAPABILITY IMAP4rev1 METADATA] hi\r\n").unwrap();
        assert!(!announced.preauth);
        assert!(announced.capabilities.unwrap().has("METADATA"));
    }
}
