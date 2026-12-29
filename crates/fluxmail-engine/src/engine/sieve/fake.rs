//! A ManageSieve server for the engine's tests: scripts kept in memory, the
//! capabilities and the script check scripted, every change recorded.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use fluxmail_proto::{Endpoint, SieveScript};

use crate::testing::{PASSWORD, imap_settings};
use crate::{
    Credential, Interrupt, Login, RemoteError, RemoteErrorKind, SieveCapabilities, SieveConnector,
    SieveSession,
};

#[derive(Default)]
struct State {
    scripts: BTreeMap<String, SieveScript>,
    capabilities: SieveCapabilities,
    /// What `CHECKSCRIPT` says to every script, when it refuses.
    refusal: Option<String>,
    /// What `CHECKSCRIPT` and `PUTSCRIPT` warn about.
    warnings: Vec<String>,
    /// Whether `HAVESPACE` says the quota is used up.
    full: bool,
    spaces: Vec<(String, usize)>,
    calls: Vec<String>,
    /// How many sessions were opened, and how many `NOOP` probes were asked.
    connects: usize,
    probes: usize,
    /// Counts the times the server dropped every open session; a session
    /// opened before the last one no longer answers.
    drops: usize,
}

/// Connect to it on port 4190 as the test fixture's account.
#[derive(Clone, Default)]
pub(crate) struct Server(Arc<Mutex<State>>);

impl Server {
    /// A server that knows RFC 5804's `CHECKSCRIPT` and offers `extensions`.
    pub(crate) fn offering(extensions: &[&str]) -> Self {
        let server = Self::default();
        {
            let mut state = server.0.lock().unwrap();
            state.capabilities.version = Some("1.0".to_owned());
            state.capabilities.extensions =
                extensions.iter().map(|name| (*name).to_owned()).collect();
        }
        server
    }

    /// A server that predates RFC 5804's `VERSION`: no `CHECKSCRIPT`, no
    /// `RENAMESCRIPT`, no `NOOP`.
    pub(crate) fn legacy(extensions: &[&str]) -> Self {
        let server = Self::offering(extensions);
        server.0.lock().unwrap().capabilities.version = None;
        server
    }

    /// Names the server's software.
    pub(crate) fn implementation(&self, name: &str) {
        self.0.lock().unwrap().capabilities.implementation = Some(name.to_owned());
    }

    /// Makes `CHECKSCRIPT` refuse every script with `message`.
    pub(crate) fn refuse_scripts(&self, message: &str) {
        self.0.lock().unwrap().refusal = Some(message.to_owned());
    }

    /// Makes the server warn about every script it checks or stores.
    pub(crate) fn warn_about_scripts(&self, warnings: &[&str]) {
        self.0.lock().unwrap().warnings = warnings.iter().map(|line| (*line).to_owned()).collect();
    }

    /// Makes `HAVESPACE` say the quota is used up.
    pub(crate) fn fill_quota(&self) {
        self.0.lock().unwrap().full = true;
    }

    /// What `HAVESPACE` was asked about, in order: script name and size.
    pub(crate) fn spaces(&self) -> Vec<(String, usize)> {
        self.0.lock().unwrap().spaces.clone()
    }

    pub(crate) fn add(&self, name: &str, active: bool, content: &str) {
        self.0.lock().unwrap().scripts.insert(
            name.to_owned(),
            SieveScript {
                name: name.to_owned(),
                active,
                content: content.to_owned(),
            },
        );
    }

    pub(crate) fn script(&self, name: &str) -> Option<SieveScript> {
        self.0.lock().unwrap().scripts.get(name).cloned()
    }

    /// The commands that changed or checked something, in order: `check`,
    /// `put <name>`, `activate <name>`, `delete <name>`, `rename <from>
    /// <to>`.
    pub(crate) fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().calls.clone()
    }

    /// How many sessions were opened.
    pub(crate) fn connects(&self) -> usize {
        self.0.lock().unwrap().connects
    }

    /// How many times a session was probed with `NOOP`.
    pub(crate) fn probes(&self) -> usize {
        self.0.lock().unwrap().probes
    }

    /// A session as a store server hands it out over the account's own
    /// connection (JMAP, RFC 9661): there is no sign-in to ask for.
    pub(crate) fn session(&self) -> Box<dyn SieveSession> {
        let mut state = self.0.lock().unwrap();
        state.connects += 1;
        Box::new(Session {
            server: self.clone(),
            capabilities: state.capabilities.clone(),
            opened_at: state.drops,
        })
    }

    /// The server drops every open session, as it does when they sit idle:
    /// they no longer answer. New sessions connect as before.
    pub(crate) fn drop_sessions(&self) {
        self.0.lock().unwrap().drops += 1;
    }
}

struct Session {
    server: Server,
    capabilities: SieveCapabilities,
    /// What [`State::drops`] was when the session opened.
    opened_at: usize,
}

impl Session {
    fn note(&self, call: String) {
        self.server.0.lock().unwrap().calls.push(call);
    }
}

impl SieveConnector for Server {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn SieveSession>, RemoteError> {
        if server.port != 4190 {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                format!("unexpected Sieve port {}", server.port),
            ));
        }
        if login.username != imap_settings().username
            || !matches!(login.credential, Credential::Password(PASSWORD))
        {
            return Err(RemoteError::new(
                RemoteErrorKind::Rejected,
                "unexpected Sieve credentials",
            ));
        }
        let mut state = self.0.lock().unwrap();
        state.connects += 1;
        let capabilities = state.capabilities.clone();
        let opened_at = state.drops;
        drop(state);
        Ok(Box::new(Session {
            server: self.clone(),
            capabilities,
            opened_at,
        }))
    }
}

impl SieveSession for Session {
    fn list(&mut self) -> Result<Vec<(String, bool)>, RemoteError> {
        Ok(self
            .server
            .0
            .lock()
            .unwrap()
            .scripts
            .values()
            .map(|script| (script.name.clone(), script.active))
            .collect())
    }

    fn get(&mut self, name: &str) -> Result<String, RemoteError> {
        self.server
            .script(name)
            .map(|script| script.content)
            .ok_or_else(|| RemoteError::new(RemoteErrorKind::Protocol, "no such script"))
    }

    fn check(&mut self, _: &str) -> Result<Vec<String>, RemoteError> {
        self.note("check".to_owned());
        if self.capabilities.version.is_none() {
            return Err(RemoteError::new(
                RemoteErrorKind::Unsupported,
                "the server does not support CHECKSCRIPT",
            ));
        }
        let state = self.server.0.lock().unwrap();
        match &state.refusal {
            Some(message) => Err(RemoteError::new(
                RemoteErrorKind::InvalidInput,
                format!("the server refused the script: {message}"),
            )),
            None => Ok(state.warnings.clone()),
        }
    }

    fn have_space(&mut self, name: &str, size: usize) -> Result<(), RemoteError> {
        let mut state = self.server.0.lock().unwrap();
        state.spaces.push((name.to_owned(), size));
        if state.full {
            return Err(RemoteError::new(
                RemoteErrorKind::OverQuota,
                "the server has no room for the script",
            ));
        }
        Ok(())
    }

    fn put(&mut self, name: &str, content: &str) -> Result<Vec<String>, RemoteError> {
        self.note(format!("put {name}"));
        let mut state = self.server.0.lock().unwrap();
        let active = state.scripts.get(name).is_some_and(|script| script.active);
        state.scripts.insert(
            name.to_owned(),
            SieveScript {
                name: name.into(),
                active,
                content: content.into(),
            },
        );
        Ok(state.warnings.clone())
    }

    fn delete(&mut self, name: &str) -> Result<(), RemoteError> {
        self.note(format!("delete {name}"));
        let mut state = self.server.0.lock().unwrap();
        if state.scripts.get(name).is_some_and(|script| script.active) {
            return Err(RemoteError::new(
                RemoteErrorKind::Protocol,
                "script is active",
            ));
        }
        state.scripts.remove(name);
        Ok(())
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), RemoteError> {
        self.note(format!("rename {from} {to}"));
        let mut state = self.server.0.lock().unwrap();
        if state.scripts.contains_key(to) {
            return Err(RemoteError::new(
                RemoteErrorKind::Protocol,
                format!("a script named {to:?} already exists"),
            ));
        }
        let Some(mut script) = state.scripts.remove(from) else {
            return Err(RemoteError::new(
                RemoteErrorKind::Protocol,
                format!("there is no script named {from:?}"),
            ));
        };
        script.name = to.to_owned();
        state.scripts.insert(to.to_owned(), script);
        Ok(())
    }

    fn unauthenticate(&mut self) -> Result<(), RemoteError> {
        self.note("unauthenticate".to_owned());
        Ok(())
    }

    fn noop(&mut self) -> Result<(), RemoteError> {
        let mut state = self.server.0.lock().unwrap();
        state.probes += 1;
        if self.capabilities.version.is_none() {
            return Err(RemoteError::new(
                RemoteErrorKind::Unsupported,
                "the server does not support NOOP",
            ));
        }
        if state.drops != self.opened_at {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "the server closed the connection",
            ));
        }
        Ok(())
    }

    fn activate(&mut self, name: Option<&str>) -> Result<(), RemoteError> {
        self.note(format!("activate {}", name.unwrap_or("")));
        for script in self.server.0.lock().unwrap().scripts.values_mut() {
            script.active = name == Some(script.name.as_str());
        }
        Ok(())
    }

    fn capabilities(&self) -> &SieveCapabilities {
        &self.capabilities
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        None
    }

    fn logout(&mut self) {}
}
