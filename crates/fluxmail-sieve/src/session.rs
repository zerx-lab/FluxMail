//! A logged-in ManageSieve session and the script commands on it.

use std::sync::Arc;

use fluxmail_engine::{Interrupt, RemoteError, SieveCapabilities, SieveSession};

use crate::capabilities::Capabilities;
use crate::error::{invalid, no_connection, protocol, unsupported};
use crate::wire::{Channel, Command, Response, Status, Token, Verdict, malformed};

/// One logged-in connection. A call that fails on the network, or on a
/// response it cannot read, closes the session for good: the next response
/// would no longer line up with its command. A `NO` does not.
pub(crate) struct ManageSieveSession {
    pub(crate) channel: Channel,
    pub(crate) capabilities: Capabilities,
    closed: bool,
}

impl ManageSieveSession {
    pub(crate) fn new(channel: Channel, capabilities: Capabilities) -> Self {
        Self {
            channel,
            capabilities,
            closed: false,
        }
    }

    /// Runs `body` on the connection, closing the session if it fails.
    pub(crate) fn transact<T>(
        &mut self,
        body: impl FnOnce(&mut Channel) -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        if self.closed || self.channel.link().interrupted() {
            return Err(no_connection("the session is closed"));
        }
        let outcome = body(&mut self.channel);
        if outcome.is_err() {
            self.closed = true;
        }
        outcome
    }

    /// Sends `command` and reads its response, whatever its verdict.
    pub(crate) fn call(&mut self, command: Command) -> Result<Response, RemoteError> {
        let bytes = command.into_bytes();
        self.transact(|channel| {
            channel.send(&bytes)?;
            read_response(channel)
        })
    }

    /// [`call`](Self::call) that turns a `NO` into the error `what` names.
    pub(crate) fn call_ok(
        &mut self,
        what: &str,
        command: Command,
    ) -> Result<Response, RemoteError> {
        let response = self.call(command)?;
        require_ok(what, response)
    }

    /// Sends two commands in one write and reads both responses. For
    /// commands that do not depend on each other and that RFC 5804 allows
    /// in one group (it forbids `AUTHENTICATE`, `STARTTLS` and `HAVESPACE`
    /// anywhere but last).
    fn call_pair(
        &mut self,
        first: Command,
        second: Command,
    ) -> Result<(Response, Response), RemoteError> {
        let mut bytes = first.into_bytes();
        bytes.extend_from_slice(&second.into_bytes());
        self.transact(|channel| {
            channel.send(&bytes)?;
            let first = read_response(channel)?;
            let second = read_response(channel)?;
            Ok((first, second))
        })
    }

    fn get_bytes(&mut self, name: &str) -> Result<Vec<u8>, RemoteError> {
        let name = script_name(name)?;
        let response = self.call_ok("GETSCRIPT", Command::new("GETSCRIPT").string(name))?;
        script_text(response)
    }

    /// Stores a script after asking whether the server has room for it.
    /// `HAVESPACE` costs a round trip but spares uploading a script that a
    /// full quota would refuse; a server that answers it with anything but a
    /// quota error (it may not know the command) is asked to store the
    /// script anyway, and has the final word.
    fn put_bytes(&mut self, name: &str, content: &[u8]) -> Result<(), RemoteError> {
        let name = script_name(name)?;
        let size = u32::try_from(content.len())
            .map_err(|_| protocol("the script is larger than the protocol allows"))?;
        let space = self.call(Command::new("HAVESPACE").string(name).number(size))?;
        if space.status.verdict == Verdict::No && space.status.has_code("QUOTA") {
            return Err(refused("HAVESPACE", &space.status));
        }
        let stored = self.call_ok(
            "PUTSCRIPT",
            Command::new("PUTSCRIPT").string(name).literal(content),
        )?;
        if stored.status.has_code("WARNINGS") {
            log::warn!(
                "ManageSieve server warns about script {name:?}: {}",
                stored.status.text
            );
        }
        Ok(())
    }

    /// `RENAMESCRIPT` for servers that predate it (RFC 5804 section 2.11):
    /// list and download in one round trip, upload under the new name,
    /// move the active mark over, delete the old script. A failure before
    /// the upload leaves the server as it was; one after it removes the
    /// copy again.
    fn rename_emulated(&mut self, from: &str, to: &str) -> Result<(), RemoteError> {
        let (listing, download) = self.call_pair(
            Command::new("LISTSCRIPTS"),
            Command::new("GETSCRIPT").string(from),
        )?;
        let scripts = parse_listing(require_ok("LISTSCRIPTS", listing)?)?;
        let Some((_, was_active)) = scripts.iter().find(|(name, _)| name == from) else {
            return Err(protocol(format!("there is no script named {from:?}")));
        };
        let was_active = *was_active;
        if scripts.iter().any(|(name, _)| name == to) {
            return Err(protocol(format!("a script named {to:?} already exists")));
        }
        let content = script_text(require_ok("GETSCRIPT", download)?)?;
        self.put_bytes(to, &content)?;
        if was_active
            && let Err(error) = self.call_ok("SETACTIVE", Command::new("SETACTIVE").string(to))
        {
            // Best effort: the copy is of no use without the switch.
            self.call(Command::new("DELETESCRIPT").string(to)).ok();
            return Err(error);
        }
        self.call_ok("DELETESCRIPT", Command::new("DELETESCRIPT").string(from))?;
        Ok(())
    }
}

impl SieveSession for ManageSieveSession {
    fn list(&mut self) -> Result<Vec<(String, bool)>, RemoteError> {
        let response = self.call_ok("LISTSCRIPTS", Command::new("LISTSCRIPTS"))?;
        parse_listing(response)
    }

    fn get(&mut self, name: &str) -> Result<String, RemoteError> {
        String::from_utf8(self.get_bytes(name)?)
            .map_err(|_| protocol(format!("script {name:?} is not valid UTF-8")))
    }

    fn check(&mut self, content: &str) -> Result<(), RemoteError> {
        if !self.capabilities.rfc5804() {
            return Err(unsupported("the server does not support CHECKSCRIPT"));
        }
        let response = self.call(Command::new("CHECKSCRIPT").literal(content.as_bytes()))?;
        if response.status.verdict == Verdict::Ok {
            if response.status.has_code("WARNINGS") {
                log::warn!(
                    "ManageSieve server warns about a script: {}",
                    response.status.text
                );
            }
            Ok(())
        } else {
            Err(invalid(format!(
                "the server refused the script: {}",
                response.status.describe()
            )))
        }
    }

    fn put(&mut self, name: &str, content: &str) -> Result<(), RemoteError> {
        self.put_bytes(name, content.as_bytes())
    }

    fn delete(&mut self, name: &str) -> Result<(), RemoteError> {
        let name = script_name(name)?;
        self.call_ok("DELETESCRIPT", Command::new("DELETESCRIPT").string(name))
            .map(drop)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), RemoteError> {
        let from = script_name(from)?;
        let to = script_name(to)?;
        if self.capabilities.rfc5804() {
            self.call_ok(
                "RENAMESCRIPT",
                Command::new("RENAMESCRIPT").string(from).string(to),
            )
            .map(drop)
        } else {
            self.rename_emulated(from, to)
        }
    }

    fn activate(&mut self, name: Option<&str>) -> Result<(), RemoteError> {
        let name = match name {
            Some(name) => script_name(name)?,
            // The empty name switches every script off.
            None => "",
        };
        self.call_ok("SETACTIVE", Command::new("SETACTIVE").string(name))
            .map(drop)
    }

    fn capabilities(&self) -> &SieveCapabilities {
        &self.capabilities.sieve
    }

    fn noop(&mut self) -> Result<(), RemoteError> {
        if !self.capabilities.rfc5804() {
            return Err(unsupported("the server does not support NOOP"));
        }
        self.call_ok("NOOP", Command::new("NOOP")).map(drop)
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        let link: Arc<dyn Interrupt> = Arc::clone(self.channel.link()) as Arc<dyn Interrupt>;
        Some(link)
    }

    fn logout(&mut self) {
        if !self.closed {
            // The goodbye is a courtesy: whether it arrives changes nothing.
            let goodbye = Command::new("LOGOUT").into_bytes();
            self.channel
                .send(&goodbye)
                .and_then(|()| self.channel.response())
                .ok();
        }
        self.closed = true;
        self.channel.link().close();
    }
}

/// The next response, with a `BYE` taken for what it is: the server hanging
/// up.
pub(crate) fn read_response(channel: &mut Channel) -> Result<Response, RemoteError> {
    let response = channel.response()?;
    if response.status.verdict == Verdict::Bye {
        return Err(no_connection(format!(
            "the server ended the session: {}",
            response.status.describe()
        )));
    }
    Ok(response)
}

/// The response, unless its verdict is `NO`: then the error carrying the
/// server's message.
fn require_ok(what: &str, response: Response) -> Result<Response, RemoteError> {
    if response.status.verdict == Verdict::Ok {
        Ok(response)
    } else {
        Err(refused(what, &response.status))
    }
}

fn refused(what: &str, status: &Status) -> RemoteError {
    protocol(format!("the server refused {what}: {}", status.describe()))
}

/// Script names are never empty: the empty name means "no script" to
/// `SETACTIVE` and is not a script.
fn script_name(name: &str) -> Result<&str, RemoteError> {
    if name.is_empty() {
        Err(protocol("a script name cannot be empty"))
    } else {
        Ok(name)
    }
}

/// The script text of a `GETSCRIPT` response: one string.
fn script_text(response: Response) -> Result<Vec<u8>, RemoteError> {
    let mut lines = response.lines.into_iter();
    match (lines.next(), lines.next()) {
        (Some(line), None) => match <[Token; 1]>::try_from(line) {
            Ok([Token::Text(bytes)]) => Ok(bytes),
            _ => Err(malformed("a script is not a string")),
        },
        _ => Err(malformed("a script response has no single string")),
    }
}

/// The scripts of a `LISTSCRIPTS` response: a name per line, `ACTIVE` after
/// the one in use.
fn parse_listing(response: Response) -> Result<Vec<(String, bool)>, RemoteError> {
    response
        .lines
        .into_iter()
        .map(|line| {
            let mut tokens = line.into_iter();
            let name = match tokens.next() {
                Some(Token::Text(name)) => String::from_utf8(name)
                    .map_err(|_| malformed("a script name is not valid UTF-8"))?,
                _ => return Err(malformed("a script listing line has no name")),
            };
            let active = match tokens.next() {
                None => false,
                Some(Token::Atom(flag)) if flag.eq_ignore_ascii_case("ACTIVE") => true,
                Some(_) => return Err(malformed("a script listing line has an unknown flag")),
            };
            if tokens.next().is_some() {
                return Err(malformed("a script listing line has trailing parts"));
            }
            Ok((name, active))
        })
        .collect()
}
