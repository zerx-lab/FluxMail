//! The account's identities (RFC 8621 §6), kept in step with
//! `Identity/changes` the way [`folders`](crate::folders) keeps mailboxes:
//! the first look is an `Identity/get` of everything, later ones fetch only
//! what changed, and a server that cannot say what changed is asked for
//! everything again.

use std::collections::BTreeMap;

use fluxmail_engine::{RemoteError, ServerIdentity};
use serde_json::json;

use crate::api::{Batch, ChangesResult, GetResult, unsupported};
use crate::client::JmapSession;
use crate::email::IdentityDoc;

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
