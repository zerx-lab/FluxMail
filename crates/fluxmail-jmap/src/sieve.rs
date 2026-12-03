//! The account's filter rules as a Sieve script on the server (RFC 9661),
//! written and read back with the codec the engine uses for ManageSieve
//! ([`rule_script`]).
//!
//! JMAP names mailboxes by id, so the script files mail by id too
//! (`fileinto :mailboxid`, RFC 9042, [`Naming::MailboxId`]): a rule keeps
//! working when the folder is renamed, and no folder path (whose separator
//! differs between servers) is ever written. A server whose Sieve lacks the
//! `mailboxid` extension refuses the rules that file mail.
//!
//! The rules live in the account's active script when it is FluxMail's, else
//! in the script called [`SCRIPT_NAME`]. An active script FluxMail did not
//! write is never replaced. The automatic reply is not part of the script:
//! JMAP has its own object for it (see `vacation.rs`).

use fluxmail_engine::rule_script::{self, Account, Naming, Refusal, SCRIPT_NAME, Script};
use fluxmail_engine::{RemoteError, RemoteErrorKind, ServerRule, SieveCapabilities};
use fluxmail_proto::MailboxRole;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Batch, GetResult, SetResult, nullable, protocol, single, unsupported};
use crate::client::JmapSession;
use crate::session::{SieveCapability, expand};

/// The media type of Sieve script content (RFC 5228 §1.2).
pub(crate) const SIEVE_TYPE: &str = "application/sieve";

/// The creation id of the script a first save makes.
const CREATION: &str = "rules";

/// A `SieveScript` as `SieveScript/get` returns it (RFC 9661 §2.1).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScriptDoc {
    pub(crate) id: String,
    #[serde(default, deserialize_with = "nullable")]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) blob_id: Option<String>,
    #[serde(default)]
    pub(crate) is_active: bool,
}

/// What the account's script is to FluxMail.
enum State {
    /// No script, or a blank one: no rules yet.
    Empty,
    /// FluxMail wrote it.
    Ours(Script),
    /// Somebody else did, or FluxMail's was edited since: it must not be
    /// replaced.
    Foreign,
}

/// The script rules live in and its state.
struct Managed {
    /// The script's id on the server; `None` before the first save.
    id: Option<String>,
    state: State,
}

impl JmapSession {
    /// What the account's Sieve engine offers, or why it has none.
    pub(crate) fn sieve_capability(&self) -> Result<&SieveCapability, RemoteError> {
        self.session
            .sieve
            .as_ref()
            .ok_or_else(|| unsupported("the account has no Sieve scripts (no sieve capability)"))
    }

    /// Every script of the account, with the id and blob of each.
    pub(crate) fn script_docs(&mut self) -> Result<Vec<ScriptDoc>, RemoteError> {
        let account = self.account();
        let mut batch = Batch::new();
        let get = batch.call(
            "SieveScript/get",
            &account,
            json!({ "ids": null, "properties": ["name", "blobId", "isActive"] }),
        );
        let reply = self.run(&batch)?;
        let got: GetResult<ScriptDoc> = reply.require(&get)?;
        Ok(got.list)
    }

    /// The id of the account's trash mailbox, which `Delete` files into.
    fn trash_id(&mut self) -> Result<Option<String>, RemoteError> {
        Ok(self
            .list_folders()?
            .into_iter()
            .find(|folder| folder.role == Some(MailboxRole::Trash))
            .map(|folder| folder.id))
    }

    /// The script FluxMail's rules live in: the active one, else the one
    /// called [`SCRIPT_NAME`].
    fn managed_script(&mut self, trash: Option<&str>) -> Result<Managed, RemoteError> {
        let mut scripts = self.script_docs()?;
        let found = scripts
            .iter()
            .position(|script| script.is_active)
            .or_else(|| scripts.iter().position(|script| script.name == SCRIPT_NAME));
        let Some(found) = found else {
            return Ok(Managed {
                id: None,
                state: State::Empty,
            });
        };
        let script = scripts.swap_remove(found);
        let blob = script.blob_id.ok_or_else(|| {
            protocol(format!(
                "the server names no content for the Sieve script {:?}",
                script.name
            ))
        })?;
        let bytes = self
            .download(&blob, "script.sieve", SIEVE_TYPE)?
            .ok_or_else(|| {
                protocol(format!(
                    "the server has no content for the Sieve script {:?}",
                    script.name
                ))
            })?;
        let account = Account {
            trash,
            identities: &[],
            folders: &[],
        };
        let state = match String::from_utf8(bytes) {
            Ok(content) if content.trim().is_empty() => State::Empty,
            Ok(content) => match rule_script::parse_with(&content, &account, Naming::MailboxId) {
                Some(script) => State::Ours(script),
                None => State::Foreign,
            },
            Err(_) => State::Foreign,
        };
        Ok(Managed {
            id: Some(script.id),
            state,
        })
    }

    /// The account's filter rules, folders named by mailbox id; none when
    /// there is no script yet.
    pub(crate) fn rules(&mut self) -> Result<Vec<ServerRule>, RemoteError> {
        self.sieve_capability()?;
        let trash = self.trash_id()?;
        match self.managed_script(trash.as_deref())?.state {
            State::Empty => Ok(Vec::new()),
            State::Ours(script) => Ok(script.rules),
            State::Foreign => Err(foreign()),
        }
    }

    /// Replaces the account's filter rules with `rules` and makes their
    /// script the active one. Returns the rules as the script reads back.
    pub(crate) fn set_rules(
        &mut self,
        rules: &[ServerRule],
    ) -> Result<Vec<ServerRule>, RemoteError> {
        let capability = self.sieve_capability()?.clone();
        let trash = self.trash_id()?;
        let managed = self.managed_script(trash.as_deref())?;
        let current = match managed.state {
            State::Foreign => return Err(foreign()),
            State::Empty => Script::default(),
            State::Ours(script) => script,
        };
        // The reply lives in the account's `VacationResponse`; one an
        // earlier script held is kept as it is.
        let script = Script {
            rules: rules.to_vec(),
            vacation: current.vacation,
        };
        let capabilities = capabilities_of(&capability);
        // JMAP keeps its identities (and the reply) apart from the script.
        let account = Account {
            trash: trash.as_deref(),
            identities: &[],
            folders: &[],
        };
        let content =
            rule_script::generate_with(&script, &capabilities, &account, Naming::MailboxId)
                .map_err(refused)?;
        if let Some(most) = capability.max_script_size
            && u64::try_from(content.len()).is_ok_and(|length| length > most)
        {
            return Err(RemoteError::new(
                RemoteErrorKind::InvalidInput,
                format!(
                    "the rules make a Sieve script of {} bytes, and the server stores {most} at most",
                    content.len()
                ),
            ));
        }
        let stored = rule_script::parse_with(&content, &account, Naming::MailboxId)
            .ok_or_else(|| protocol("the Sieve script written for the rules does not read back"))?
            .rules;
        let blob = self.upload_script(content.as_bytes())?;

        let account = self.account();
        let mut batch = Batch::new();
        let (args, id) = match &managed.id {
            Some(id) => (
                json!({
                    "update": single(id, json!({ "blobId": blob })),
                    "onSuccessActivateScript": id,
                }),
                id.clone(),
            ),
            None => (
                json!({
                    "create": single(CREATION, json!({ "name": SCRIPT_NAME, "blobId": blob })),
                    "onSuccessActivateScript": format!("#{CREATION}"),
                }),
                CREATION.to_owned(),
            ),
        };
        let set = batch.call("SieveScript/set", &account, args);
        let reply = self.run(&batch)?;
        let result: SetResult = reply.require(&set)?;
        let saved = match managed.id {
            Some(_) => {
                if let Some(error) = result.not_updated.get(&id) {
                    return Err(error.describe("cannot save the filter rules"));
                }
                result.updated.get(&id)
            }
            None => {
                if let Some(error) = result.not_created.get(&id) {
                    return Err(error.describe("cannot save the filter rules"));
                }
                result.created.get(&id)
            }
        };
        // The server says `isActive` of what it activated (RFC 9661 §2.4).
        let Some(saved) = saved else {
            return Err(protocol(
                "the server did not confirm the save of the filter rules",
            ));
        };
        if saved.get("isActive").and_then(Value::as_bool) == Some(false) {
            return Err(protocol(
                "the server saved the filter rules but did not turn their script on",
            ));
        }
        Ok(stored)
    }

    /// Uploads Sieve script content as a blob; returns its id.
    pub(crate) fn upload_script(&mut self, content: &[u8]) -> Result<String, RemoteError> {
        if let Some(max) = self.session.limits.max_upload
            && u64::try_from(content.len()).is_ok_and(|length| length > max)
        {
            return Err(protocol(format!(
                "the Sieve script ({} bytes) is larger than the server accepts ({max} bytes)",
                content.len()
            )));
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Uploaded {
            blob_id: String,
        }
        let url = expand(
            &self.session.upload_url,
            &[("accountId", self.session.account_id.as_str())],
        );
        let bytes = self.http.upload(&url, SIEVE_TYPE, content)?;
        serde_json::from_slice::<Uploaded>(&bytes)
            .map(|uploaded| uploaded.blob_id)
            .map_err(|error| protocol(format!("malformed upload response: {error}")))
    }
}

/// What the account's Sieve capability says, as the script codec reads it.
pub(crate) fn capabilities_of(capability: &SieveCapability) -> SieveCapabilities {
    SieveCapabilities {
        implementation: capability.implementation.clone(),
        extensions: capability.extensions.clone(),
        max_redirects: capability.max_redirects,
        notify: capability.notification_methods.clone(),
        ..SieveCapabilities::default()
    }
}

fn foreign() -> RemoteError {
    unsupported(
        "the account's active Sieve script was not written by FluxMail, and replacing it would lose it: turn it off or delete it first",
    )
}

fn refused(refusal: Refusal) -> RemoteError {
    match refusal {
        Refusal::Unsupported(message) => unsupported(message),
        Refusal::Invalid(message) => RemoteError::new(RemoteErrorKind::InvalidInput, message),
    }
}
