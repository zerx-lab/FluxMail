//! A logged-in ManageSieve session and the script commands on it.

use std::sync::Arc;

use fluxmail_engine::{Interrupt, RemoteError, RemoteErrorKind, SieveCapabilities, SieveSession};

use crate::capabilities::Capabilities;
use crate::error::{deferred, invalid, no_connection, over_quota, protocol, unsupported};
use crate::wire::{Channel, Command, Response, Status, Token, Verdict, malformed};

/// One logged-in connection. A call that fails on the network, or on a
/// response it cannot read, closes the session for good: the next response
/// would no longer line up with its command. A `NO` does not.
pub(crate) struct ManageSieveSession {
    pub(crate) channel: Channel,
    pub(crate) capabilities: Capabilities,
    closed: bool,
    /// `UNAUTHENTICATE` took the sign-in back: the connection is open, but
    /// no script command works on it.
    signed_out: bool,
}

impl ManageSieveSession {
    pub(crate) fn new(channel: Channel, capabilities: Capabilities) -> Self {
        Self {
            channel,
            capabilities,
            closed: false,
            signed_out: false,
        }
    }

    /// Runs `body` on the connection, closing the session if it fails.
    pub(crate) fn transact<T>(
        &mut self,
        body: impl FnOnce(&mut Channel) -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        if self.signed_out {
            return Err(protocol("the session is signed out"));
        }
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

    /// Asks whether the server has room for a script. A server that does not
    /// know `HAVESPACE` (it answers `NO` without a code about room or about
    /// trying later) is [`RemoteErrorKind::Unsupported`]: the caller stores
    /// the script anyway, and the server has the final word.
    fn space(&mut self, name: &str, size: usize) -> Result<(), RemoteError> {
        let name = script_name(name)?;
        let size = u32::try_from(size)
            .map_err(|_| protocol("the script is larger than the protocol allows"))?;
        let space = self.call(Command::new("HAVESPACE").string(name).number(size))?;
        if space.status.verdict == Verdict::Ok {
            Ok(())
        } else if space.status.has_code("QUOTA") || space.status.has_code("TRYLATER") {
            Err(refused("HAVESPACE", &space.status))
        } else {
            Err(unsupported(format!(
                "the server does not answer HAVESPACE: {}",
                space.status.describe()
            )))
        }
    }

    /// Stores a script; the warnings the server gives come back.
    fn put_bytes(&mut self, name: &str, content: &[u8]) -> Result<Vec<String>, RemoteError> {
        let name = script_name(name)?;
        let stored = self.call_ok(
            "PUTSCRIPT",
            Command::new("PUTSCRIPT").string(name).literal(content),
        )?;
        Ok(warnings(&stored.status))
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
        match self.space(to, content.len()) {
            Err(error) if error.kind == RemoteErrorKind::Unsupported => {}
            space => space?,
        }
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

    fn check(&mut self, content: &str) -> Result<Vec<String>, RemoteError> {
        if !self.capabilities.rfc5804() {
            return Err(unsupported("the server does not support CHECKSCRIPT"));
        }
        let response = self.call(Command::new("CHECKSCRIPT").literal(content.as_bytes()))?;
        if response.status.verdict == Verdict::Ok {
            Ok(warnings(&response.status))
        } else if response.status.has_code("TRYLATER") {
            Err(refused("CHECKSCRIPT", &response.status))
        } else {
            Err(invalid(format!(
                "the server refused the script: {}",
                response.status.describe()
            )))
        }
    }

    fn have_space(&mut self, name: &str, size: usize) -> Result<(), RemoteError> {
        self.space(name, size)
    }

    fn put(&mut self, name: &str, content: &str) -> Result<Vec<String>, RemoteError> {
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

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        let link: Arc<dyn Interrupt> = Arc::clone(self.channel.link()) as Arc<dyn Interrupt>;
        Some(link)
    }

    fn unauthenticate(&mut self) -> Result<(), RemoteError> {
        if !self.capabilities.unauthenticate {
            return Err(unsupported("the server does not support UNAUTHENTICATE"));
        }
        self.call_ok("UNAUTHENTICATE", Command::new("UNAUTHENTICATE"))?;
        self.signed_out = true;
        Ok(())
    }

    fn noop(&mut self) -> Result<(), RemoteError> {
        if !self.capabilities.rfc5804() {
            return Err(unsupported("the server does not support NOOP"));
        }
        self.call_ok("NOOP", Command::new("NOOP")).map(drop)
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
        return Err(ended(&response.status));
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

/// What the server's `NO` to `what` means: `TRYLATER` says it cannot take
/// the request now, `QUOTA` that its room for scripts is used up; anything
/// else is a refusal of this request.
fn refused(what: &str, status: &Status) -> RemoteError {
    let message = format!("the server refused {what}: {}", status.describe());
    if status.has_code("TRYLATER") {
        deferred(message)
    } else if status.has_code("QUOTA") {
        over_quota(message)
    } else {
        protocol(message)
    }
}

/// The error for a server that said `BYE`: hanging up, with `TRYLATER` for
/// a server that cannot take the session now.
pub(crate) fn ended(status: &Status) -> RemoteError {
    let message = format!("the server ended the session: {}", status.describe());
    if status.has_code("TRYLATER") {
        deferred(message)
    } else {
        no_connection(message)
    }
}

/// What the server warned about when it took a script (`WARNINGS`), one
/// entry per line of its message; empty when it did not.
fn warnings(status: &Status) -> Vec<String> {
    if !status.has_code("WARNINGS") {
        return Vec::new();
    }
    let lines: Vec<String> = status
        .text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    if lines.is_empty() {
        vec!["the server warns about the script".to_owned()]
    } else {
        lines
    }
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
