//! The account's identities (RFC 8621 §6), kept in step with
//! `Identity/changes` the way [`folders`](crate::folders) keeps mailboxes:
//! the first look is an `Identity/get` of everything, later ones fetch only
//! what changed, and a server that cannot say what changed is asked for
//! everything again.

use std::collections::BTreeMap;

use fluxmail_engine::{RemoteError, ServerIdentity};
use serde_json::json;

use crate::api::{Batch, ChangesResult, GetResult, SetResult, protocol, single, unsupported};
use crate::client::JmapSession;
use crate::email::IdentityDoc;

/// The creation id of the one identity a request makes.
const CREATED: &str = "i";

/// The identities as of a state of the server.
#[derive(Debug)]
pub(crate) struct Identities {
    state: String,
    by_id: BTreeMap<String, IdentityDoc>,
}

impl JmapSession {
    /// The identities the account sends as, current as of this call. Those
    /// that are not a mailbox (a wildcard such as `*@example.com`) are left
    /// out: the engine cannot send as them.
    pub(crate) fn server_identities(&mut self) -> Result<Vec<ServerIdentity>, RemoteError> {
        if !self.session.submission {
            return Err(unsupported(
                "the account cannot send over JMAP (no submission capability)",
            ));
        }
        let current = match self.identities.take() {
            Some(known) => match self.identity_changes(known)? {
                Some(current) => current,
                None => self.fetch_identities()?,
            },
            None => self.fetch_identities()?,
        };
        let identities = current
            .by_id
            .values()
            .cloned()
            .filter_map(IdentityDoc::into_server_identity)
            .collect();
        self.identities = Some(current);
        Ok(identities)
    }

    /// Writes the name, reply-to address and signatures of `identity` to the
    /// server identity it is bound to (`Identity/set`, RFC 8621 §6.3). The
    /// identity's `bcc`, which the engine does not keep, stays as the server
    /// has it.
    pub(crate) fn update_identity(
        &mut self,
        identity: &fluxmail_proto::Identity,
    ) -> Result<(), RemoteError> {
        let Some(remote) = identity.remote_id.as_deref() else {
            return Err(unsupported("the identity is not a JMAP identity"));
        };
        if !self.session.submission {
            return Err(unsupported(
                "the account has no identities to change (no submission capability)",
            ));
        }
        let reply_to = identity
            .reply_to
            .as_ref()
            .map(|address| json!([{ "name": null, "email": address.as_str() }]));
        let patch = json!({
            "name": identity.name,
            "replyTo": reply_to,
            "textSignature": identity.signature,
            "htmlSignature": identity.signature_html.as_deref().unwrap_or_default(),
        });
        let account = self.account();
        let mut batch = Batch::new();
        let call = batch.call(
            "Identity/set",
            &account,
            single("update", single(remote, patch)),
        );
        let reply = self.run(&batch)?;
        let set: SetResult = reply.require(&call)?;
        if let Some(error) = set.not_updated.get(remote) {
            return Err(error.describe(&format!("cannot update identity {remote}")));
        }
        if set.updated.contains_key(remote) {
            Ok(())
        } else {
            Err(protocol(format!(
                "the server did not confirm the change of identity {remote}"
            )))
        }
    }

    /// Makes an identity on the server (`Identity/set` create, RFC 8621
    /// §6.3) and returns its id. A server that does not let the account
    /// send as the address (`forbiddenFrom`) refuses, and so does this.
    pub(crate) fn create_identity(
        &mut self,
        identity: &fluxmail_proto::IdentityFields,
    ) -> Result<String, RemoteError> {
        if !self.session.submission {
            return Err(unsupported(
                "the account has no identities to make (no submission capability)",
            ));
        }
        let reply_to = identity
            .reply_to
            .as_ref()
            .map(|address| json!([{ "name": null, "email": address.as_str() }]));
        let account = self.account();
        let mut batch = Batch::new();
        let call = batch.call(
            "Identity/set",
            &account,
            json!({ "create": { CREATED: {
                "name": identity.name,
                "email": identity.address.as_str(),
                "replyTo": reply_to,
                "textSignature": identity.signature,
                "htmlSignature": identity.signature_html.as_deref().unwrap_or_default(),
            } } }),
        );
        let reply = self.run(&batch)?;
        let set: SetResult = reply.require(&call)?;
        // What sending cached may name identities that are now more.
        self.submit = None;
        match (set.created_id(CREATED), set.not_created.get(CREATED)) {
            (Some(id), _) => Ok(id.to_owned()),
            (None, Some(error)) => Err(error.describe(&format!(
                "cannot make an identity for {}",
                identity.address.as_str()
            ))),
            (None, None) => Err(protocol("the server did not create the identity")),
        }
    }

    /// Deletes the identity `remote` (`Identity/set` destroy). One that is
    /// gone already counts as deleted; one the server keeps (`forbidden`)
    /// fails the call.
    pub(crate) fn destroy_identity(&mut self, remote: &str) -> Result<(), RemoteError> {
        if !self.session.submission {
            return Err(unsupported(
                "the account has no identities to delete (no submission capability)",
            ));
        }
        let account = self.account();
        let mut batch = Batch::new();
        let call = batch.call("Identity/set", &account, json!({ "destroy": [remote] }));
        let reply = self.run(&batch)?;
        let set: SetResult = reply.require(&call)?;
        self.submit = None;
        match set.not_destroyed.get(remote) {
            Some(error) if error.kind != "notFound" => {
                Err(error.describe(&format!("cannot delete identity {remote}")))
            }
            _ => Ok(()),
        }
    }

    fn fetch_identities(&mut self) -> Result<Identities, RemoteError> {
        let account = self.account();
        let mut batch = Batch::new();
        let get = batch.call("Identity/get", &account, json!({ "ids": null }));
        let reply = self.run(&batch)?;
        let got: GetResult<IdentityDoc> = reply.require(&get)?;
        Ok(Identities {
            state: got.state,
            by_id: got
                .list
                .into_iter()
                .map(|doc| (doc.id.clone(), doc))
                .collect(),
        })
    }

    /// `known` brought up to date; `None` when the server cannot say what
    /// changed since its state.
    fn identity_changes(&mut self, known: Identities) -> Result<Option<Identities>, RemoteError> {
        let account = self.account();
        let max = self.chunk();
        let Identities {
            mut state,
            mut by_id,
        } = known;
        loop {
            let mut batch = Batch::new();
            let changes = batch.call(
                "Identity/changes",
                &account,
                json!({ "sinceState": state, "maxChanges": max }),
            );
            let created = batch.call(
                "Identity/get",
                &account,
                json!({ "#ids": changes.reference("/created") }),
            );
            let updated = batch.call(
                "Identity/get",
                &account,
                json!({ "#ids": changes.reference("/updated") }),
            );
            let reply = self.run(&batch)?;
            let changed: ChangesResult = match reply.get(&changes) {
                Ok(changed) => changed,
                Err(error) if error.is("cannotCalculateChanges") => return Ok(None),
                Err(error) => return Err(error.into_remote("Identity/changes")),
            };
            for call in [&created, &updated] {
                let got: GetResult<IdentityDoc> = reply.require(call)?;
                for doc in got.list {
                    by_id.insert(doc.id.clone(), doc);
                }
            }
            for id in &changed.destroyed {
                by_id.remove(id);
            }
            state = changed.new_state;
            if !changed.has_more_changes {
                // What sending cached may name an identity that changed.
                self.submit = None;
                return Ok(Some(Identities { state, by_id }));
            }
        }
    }
}
