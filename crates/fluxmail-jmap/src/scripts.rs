//! The account's Sieve scripts as they are, through the ManageSieve-shaped
//! [`SieveSession`] the engine's script commands use (RFC 9661
//! `SieveScript/get`, `/set` and `/validate`).
//!
//! JMAP and ManageSieve keep one set of scripts, so the commands mean the
//! same: a script is named, at most one is active, the active one cannot be
//! deleted. What differs is that JMAP addresses a script by id and takes its
//! content as an uploaded blob, and that `SieveScript/set` activates a script
//! as a side effect of a successful change (`onSuccessActivateScript`).

use std::sync::Arc;

use fluxmail_engine::{
    Interrupt, RemoteError, RemoteErrorKind, SieveCapabilities, SieveSession, StoreSession,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Batch, SetError, SetResult, protocol, single, unsupported};
use crate::client::JmapSession;
use crate::sieve::{SIEVE_TYPE, ScriptDoc, capabilities_of};

/// The creation id of the script a `put` makes.
const CREATION: &str = "script";

/// A JMAP connection taken over for the account's Sieve scripts.
pub(crate) struct Scripts {
    session: JmapSession,
    capabilities: SieveCapabilities,
    /// The most the server stores of one script, in octets.
    max_size: Option<u64>,
}

impl JmapSession {
    /// This connection as a Sieve session; refused when the account has no
    /// Sieve capability.
    pub(crate) fn scripts(self) -> Result<Scripts, RemoteError> {
        let capability = self.sieve_capability()?;
        let capabilities = capabilities_of(capability);
        let max_size = capability.max_script_size;
        Ok(Scripts {
            session: self,
            capabilities,
            max_size,
        })
    }
}

/// `SieveScript/validate`'s response (RFC 9661 §2.6).
#[derive(Deserialize)]
struct Validated {
    #[serde(default)]
    error: Option<SetError>,
}

impl Scripts {
    fn find(&mut self, name: &str) -> Result<ScriptDoc, RemoteError> {
        self.session
            .script_docs()?
            .into_iter()
            .find(|script| script.name == name)
            .ok_or_else(|| protocol(format!("there is no Sieve script called {name:?}")))
    }

    /// Runs one `SieveScript/set` and returns its response.
    fn set(&mut self, args: Value) -> Result<SetResult, RemoteError> {
        let account = self.session.account();
        let mut batch = Batch::new();
        let call = batch.call("SieveScript/set", &account, args);
        let reply = self.session.run(&batch)?;
        reply.require(&call)
    }
}

/// Why a script was refused, as the kind the engine tells apart.
fn refusal(error: &SetError, what: &str) -> RemoteError {
    let kind = match error.kind.as_str() {
        "invalidSieve" => RemoteErrorKind::InvalidInput,
        "overQuota" | "tooLarge" => RemoteErrorKind::OverQuota,
        _ => RemoteErrorKind::Protocol,
    };
    let described = error.describe(what);
    RemoteError::new(kind, described.message)
}

impl SieveSession for Scripts {
    fn list(&mut self) -> Result<Vec<(String, bool)>, RemoteError> {
        Ok(self
            .session
            .script_docs()?
            .into_iter()
            .map(|script| (script.name, script.is_active))
            .collect())
    }

    fn get(&mut self, name: &str) -> Result<String, RemoteError> {
        let script = self.find(name)?;
        let blob = script.blob_id.ok_or_else(|| {
            protocol(format!(
                "the server names no content for the Sieve script {name:?}"
            ))
        })?;
        let bytes = self
            .session
            .download(&blob, "script.sieve", SIEVE_TYPE)?
            .ok_or_else(|| {
                protocol(format!(
                    "the server has no content for the Sieve script {name:?}"
                ))
            })?;
        String::from_utf8(bytes)
            .map_err(|_| protocol(format!("the Sieve script {name:?} is not UTF-8")))
    }

    fn check(&mut self, content: &str) -> Result<Vec<String>, RemoteError> {
        let blob = self.session.upload_script(content.as_bytes())?;
        let account = self.session.account();
        let mut batch = Batch::new();
        let call = batch.call("SieveScript/validate", &account, json!({ "blobId": blob }));
        let reply = self.session.run(&batch)?;
        let validated: Validated = match reply.get(&call) {
            Ok(validated) => validated,
            Err(error) if error.is("unknownMethod") => {
                return Err(unsupported("the server cannot validate Sieve scripts"));
            }
            Err(error) => return Err(error.into_remote("SieveScript/validate")),
        };
        match validated.error {
            Some(error) => Err(refusal(&error, "the server refuses the script")),
            None => Ok(Vec::new()),
        }
    }

    fn have_space(&mut self, _name: &str, size: usize) -> Result<(), RemoteError> {
        match self.max_size {
            Some(most) if u64::try_from(size).is_ok_and(|size| size > most) => {
                Err(RemoteError::new(
                    RemoteErrorKind::OverQuota,
                    format!("the script is {size} bytes, and the server stores {most} at most"),
                ))
            }
            _ => Ok(()),
        }
    }

    fn put(&mut self, name: &str, content: &str) -> Result<Vec<String>, RemoteError> {
        let existing = self
            .session
            .script_docs()?
            .into_iter()
            .find(|script| script.name == name);
        let blob = self.session.upload_script(content.as_bytes())?;
        let what = format!("cannot store the Sieve script {name:?}");
        match existing {
            Some(script) => {
                let result = self.set(json!({
                    "update": single(&script.id, json!({ "blobId": blob })),
                }))?;
                if let Some(error) = result.not_updated.get(&script.id) {
                    return Err(refusal(error, &what));
                }
                if !result.updated.contains_key(&script.id) {
                    return Err(protocol(format!(
                        "the server did not confirm the update of the Sieve script {name:?}"
                    )));
                }
            }
            None => {
                let result = self.set(json!({
                    "create": single(CREATION, json!({ "name": name, "blobId": blob })),
                }))?;
                if let Some(error) = result.not_created.get(CREATION) {
                    return Err(refusal(error, &what));
                }
                if result.created_id(CREATION).is_none() {
                    return Err(protocol(format!(
                        "the server did not confirm the creation of the Sieve script {name:?}"
                    )));
                }
            }
        }
        Ok(Vec::new())
    }

    fn delete(&mut self, name: &str) -> Result<(), RemoteError> {
        let script = self.find(name)?;
        let result = self.set(json!({ "destroy": [script.id] }))?;
        match result.not_destroyed.get(&script.id) {
            Some(error) => Err(refusal(
                error,
                &format!("cannot delete the Sieve script {name:?}"),
            )),
            None => Ok(()),
        }
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), RemoteError> {
        let script = self.find(from)?;
        let result = self.set(json!({
            "update": single(&script.id, json!({ "name": to })),
        }))?;
        match result.not_updated.get(&script.id) {
            Some(error) => Err(refusal(
                error,
                &format!("cannot rename the Sieve script {from:?} to {to:?}"),
            )),
            None => Ok(()),
        }
    }

    fn activate(&mut self, name: Option<&str>) -> Result<(), RemoteError> {
        let Some(name) = name else {
            self.set(json!({ "onSuccessDeactivateScript": true }))?;
            return Ok(());
        };
        let script = self.find(name)?;
        if script.is_active {
            return Ok(());
        }
        let result = self.set(json!({ "onSuccessActivateScript": script.id }))?;
        let active = result
            .updated
            .get(&script.id)
            .and_then(|changed| changed.get("isActive"))
            .and_then(Value::as_bool);
        if active == Some(true) {
            Ok(())
        } else {
            Err(protocol(format!(
                "the server did not turn the Sieve script {name:?} on"
            )))
        }
    }

    fn capabilities(&self) -> &SieveCapabilities {
        &self.capabilities
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        Some(self.session.http.interrupter())
    }

    fn unauthenticate(&mut self) -> Result<(), RemoteError> {
        Err(unsupported("a JMAP connection signs in per request"))
    }

    fn noop(&mut self) -> Result<(), RemoteError> {
        Err(unsupported(
            "JMAP has nothing to ask whether a session is still there",
        ))
    }

    fn logout(&mut self) {
        StoreSession::close(&mut self.session);
    }
}
