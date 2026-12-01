//! Opening a session: greeting, authentication and client identification.

use std::sync::Arc;

use fluxmail_engine::RemoteError;
use imap_proto::Capability;

use crate::error::{from_imap, from_login, no_connection, protocol, rejected};
use crate::session::ImapSession;
use crate::transport::{Link, Stream, Wire};

/// The account's login name and password.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Credentials<'a> {
    username: &'a str,
    password: &'a str,
}

impl<'a> Credentials<'a> {
    /// Refuses a name or password that cannot be sent as is. NUL separates
    /// the fields of a `PLAIN` message, so one inside either would let the
    /// name pass as another identity; a line break would end the command.
    pub(crate) fn new(username: &'a str, password: &'a str) -> Result<Self, RemoteError> {
        let unsafe_character = |c: char| matches!(c, '\0' | '\r' | '\n');
        if username.contains(unsafe_character) || password.contains(unsafe_character) {
            return Err(rejected(
                "the user name or password contains a NUL or line break character",
            ));
        }
        Ok(Self { username, password })
    }
}

/// `AUTHENTICATE PLAIN` (RFC 4616): UTF-8 credentials, unlike `LOGIN`'s
/// quoted strings, which are ASCII.
impl imap::Authenticator for Credentials<'_> {
    type Response = Vec<u8>;

    fn process(&self, _challenge: &[u8]) -> Vec<u8> {
        let mut message = Vec::with_capacity(self.username.len() + self.password.len() + 2);
        message.push(0);
        message.extend_from_slice(self.username.as_bytes());
        message.push(0);
        message.extend_from_slice(self.password.as_bytes());
        message
    }
}

/// Reads the greeting of a fresh connection and logs in.
pub(crate) fn open(
    stream: Box<dyn Stream>,
    credentials: Credentials<'_>,
) -> Result<ImapSession, RemoteError> {
    let (wire, link) = Wire::new(stream)?;
    let mut client = imap::Client::new(wire);
    let greeting = client.read_greeting().map_err(from_imap)?;
    check_greeting(&String::from_utf8_lossy(&greeting))?;
    authenticate(client, link, credentials)
}

/// Logs in on a connection whose greeting was already consumed (the
/// plaintext part of STARTTLS read it).
pub(crate) fn open_greeted(
    stream: Box<dyn Stream>,
    credentials: Credentials<'_>,
) -> Result<ImapSession, RemoteError> {
    let (wire, link) = Wire::new(stream)?;
    authenticate(imap::Client::new(wire), link, credentials)
}

/// Accepts a `* OK` greeting. `* BYE` means the server turns the client
/// away (too many connections, maintenance): retrying later may work.
pub(crate) fn check_greeting(greeting: &str) -> Result<(), RemoteError> {
    let greeting = greeting.trim_end();
    let mut words = greeting.splitn(3, ' ');
    match (words.next(), words.next()) {
        (Some("*"), Some(status)) if status.eq_ignore_ascii_case("OK") => Ok(()),
        (Some("*"), Some(status)) if status.eq_ignore_ascii_case("BYE") => Err(no_connection(
            format!("the server turned the client away: {greeting}"),
        )),
        _ => Err(protocol(format!("unexpected greeting: {greeting}"))),
    }
}

/// `PLAIN` when the server offers it, else `LOGIN`; never `LOGIN` on a
/// server that forbids it.
fn authenticate(
    mut client: imap::Client<Wire>,
    link: Arc<Link>,
    credentials: Credentials<'_>,
) -> Result<ImapSession, RemoteError> {
    let capabilities = client.capabilities().map_err(from_imap)?;
    let plain = capabilities.iter().any(|capability| {
        matches!(capability, Capability::Auth(mechanism) if mechanism.eq_ignore_ascii_case("PLAIN"))
    });
    if !plain && has_capability(&capabilities, "LOGINDISABLED") {
        return Err(protocol("the server offers neither AUTH=PLAIN nor LOGIN"));
    }
    let outcome = if plain {
        client.authenticate("PLAIN", &credentials)
    } else {
        client.login(credentials.username, credentials.password)
    };
    let session = outcome.map_err(|(error, _client)| from_login(error))?;

    let mut session = ImapSession::new(session, link);
    session.introduce()?;
    Ok(session)
}

/// What a server offers beyond IMAP4rev1 that the session uses, read from
/// its capabilities after login.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Extensions {
    /// CONDSTORE or QRESYNC (RFC 7162, which makes the second imply the
    /// first): mod-sequences, `SELECT (CONDSTORE)`, `CHANGEDSINCE`.
    pub(crate) condstore: bool,
    /// IDLE (RFC 2177).
    pub(crate) idle: bool,
    /// LIST-STATUS (RFC 5819): `STATUS` answers inside `LIST`.
    pub(crate) list_status: bool,
    /// SPECIAL-USE (RFC 6154): `RETURN (SPECIAL-USE)` is allowed on `LIST`.
    pub(crate) special_use: bool,
}

impl Extensions {
    pub(crate) fn of(capabilities: &imap::types::Capabilities) -> Self {
        Self {
            condstore: has_capability(capabilities, "CONDSTORE")
                || has_capability(capabilities, "QRESYNC"),
            idle: has_capability(capabilities, "IDLE"),
            list_status: has_capability(capabilities, "LIST-STATUS"),
            special_use: has_capability(capabilities, "SPECIAL-USE"),
        }
    }
}

/// Whether the server advertises the extension `name` (case-insensitive).
pub(crate) fn has_capability(capabilities: &imap::types::Capabilities, name: &str) -> bool {
    capabilities.iter().any(
        |capability| matches!(capability, Capability::Atom(atom) if atom.eq_ignore_ascii_case(name)),
    )
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::RemoteErrorKind;
    use imap::Authenticator;

    use super::{Credentials, check_greeting};

    #[test]
    fn plain_message_is_nul_separated_utf8() {
        let credentials = Credentials::new("alice@example.org", "pässwörd").unwrap();
        assert_eq!(
            credentials.process(b""),
            "\0alice@example.org\0pässwörd".as_bytes()
        );
    }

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
    }

    #[test]
    fn greetings() {
        assert!(check_greeting("* OK IMAP4rev1 ready\r\n").is_ok());
        assert!(check_greeting("* ok [CAPABILITY IMAP4rev1] hi\r\n").is_ok());
        assert!(check_greeting("* OK\r\n").is_ok());

        let busy = check_greeting("* BYE Too many connections\r\n").unwrap_err();
        assert_eq!(busy.kind, RemoteErrorKind::Unreachable);
        assert!(busy.message.contains("Too many connections"));

        for greeting in [
            "* PREAUTH logged in\r\n",
            "HTTP/1.1 400 Bad Request\r\n",
            "",
        ] {
            let error = check_greeting(greeting).unwrap_err();
            assert_eq!(error.kind, RemoteErrorKind::Protocol, "{greeting:?}");
        }
    }
}
