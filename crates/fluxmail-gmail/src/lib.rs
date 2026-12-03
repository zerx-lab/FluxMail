//! Gmail REST v1 sessions for the engine's object-store driver.

mod batch;
#[cfg(test)]
mod fake;
mod folders;
mod http;
mod message;
mod rules;
mod sync;
#[cfg(test)]
mod tests;
mod upload;
mod vacation;
mod write;

use fluxmail_engine::{
    BackfillPage, Credential, Delta, Envelope, IdleOutcome, Interrupt, Login, RemoteError,
    RemoteErrorKind, RemoteFolder, RemoteItem, ServerRule, StoreConnector, StoreFeatures,
    StoreSession,
};
use fluxmail_net::Network;
use fluxmail_proto::{MessageFlags, Quota, SearchCriteria, Vacation};
use http::{Http, unsupported};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};

/// Connects to the Gmail mailbox owned by the signed-in Google user.
/// Connections go through the [`Network`] it is given: its proxy, trusted
/// certificate authorities and pins.
#[derive(Debug)]
pub struct GmailConnector {
    network: Network,
}

impl GmailConnector {
    pub fn new(network: Network) -> Self {
        Self { network }
    }
}

impl StoreConnector for GmailConnector {
    fn connect(
        &self,
        _endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        let Credential::Bearer(token) = login.credential else {
            return Err(auth_error("Gmail requires a Google OAuth access token"));
        };
        if token.is_empty() {
            return Err(auth_error("the Gmail access token is empty"));
        }
        let http = Http::new(
            &self.network,
            "https://gmail.googleapis.com/gmail/v1/users/me",
            token,
            true,
        );
        Ok(Box::new(Session::open(http, login.username)?))
    }
}

fn auth_error(message: &str) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Rejected, message)
}

fn server_identities(http: &Http) -> Result<Vec<fluxmail_engine::ServerIdentity>, RemoteError> {
    use fluxmail_engine::ServerIdentity;
    use fluxmail_proto::EmailAddress;
    use mail_parser::decoders::html::html_to_text;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SendAs {
        send_as_email: String,
        #[serde(default)]
        display_name: String,
        reply_to_address: Option<String>,
        #[serde(default)]
        signature: String,
        #[serde(default)]
        is_default: bool,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Identities {
        #[serde(default)]
        send_as: Vec<SendAs>,
    }

    let response: Identities = http.get("/settings/sendAs")?;
    response
        .send_as
        .into_iter()
        .map(|alias| {
            let parse = |address: &str| {
                EmailAddress::parse(address)
                    .map_err(|_| http::protocol("Gmail returned an invalid sending address"))
            };
            Ok(ServerIdentity {
                address: parse(&alias.send_as_email)?,
                remote_id: alias.send_as_email,
                name: alias.display_name,
                reply_to: alias
                    .reply_to_address
                    .as_deref()
                    .filter(|value| !value.is_empty())
                    .map(parse)
                    .transpose()?,
                signature: html_to_text(&alias.signature),
                signature_html: Some(alias.signature).filter(|html| !html.trim().is_empty()),
                is_default: alias.is_default,
            })
        })
        .collect()
}

struct Session(Http);

impl Session {
    fn open(http: Http, username: &str) -> Result<Self, RemoteError> {
        #[derive(Deserialize)]
        struct Profile {
            #[serde(rename = "emailAddress")]
            address: String,
        }
        let profile: Profile = http.get("/profile?fields=emailAddress")?;
        if !same_mailbox(&profile.address, username) {
            return Err(auth_error("Google authorized a different Gmail mailbox"));
        }
        Ok(Self(http))
    }
}

fn same_mailbox(left: &str, right: &str) -> bool {
    fn address(value: &str) -> Option<(&str, &str)> {
        let (name, domain) = value.rsplit_once('@')?;
        let domain = if domain.eq_ignore_ascii_case("googlemail.com") {
            "gmail.com"
        } else {
            domain
        };
        Some((name, domain))
    }
    match (address(left), address(right)) {
        (Some((a, ad)), Some((b, bd))) => a.eq_ignore_ascii_case(b) && ad.eq_ignore_ascii_case(bd),
        _ => false,
    }
}

impl StoreSession for Session {
    fn features(&self) -> StoreFeatures {
        StoreFeatures {
            rules: true,
            vacation: true,
            ..StoreFeatures::default()
        }
    }
    fn folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        folders::folders(&self.0)
    }
    fn changes(
        &mut self,
        folder: &str,
        state: Option<&str>,
        limit: u32,
    ) -> Result<Delta, RemoteError> {
        sync::changes(&self.0, folder, state, limit)
    }
    fn checkpoint_has_older(&self, state: Option<&str>) -> Option<bool> {
        Some(state.is_some_and(sync::checkpoint_has_older))
    }
    fn older(
        &mut self,
        folder: &str,
        boundary: &str,
        count: u32,
    ) -> Result<BackfillPage, RemoteError> {
        sync::older(&self.0, folder, boundary, count)
    }
    fn thread(&mut self, id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
        message::thread(&self.0, id)
    }
    fn fetch_raw(&mut self, id: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        message::fetch_raw(&self.0, id)
    }
    fn fetch_part(&mut self, id: &str, part: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        message::fetch_part(&self.0, id, part)
    }
    fn set_flags(
        &mut self,
        changes: &[(String, MessageFlags, Vec<String>)],
    ) -> Result<(), RemoteError> {
        write::set_flags(&self.0, changes)
    }
    fn unread_ids(&mut self, folder: &str, before: i64) -> Result<Vec<String>, RemoteError> {
        sync::unread_ids(&self.0, folder, before)
    }
    fn mark_read(&mut self, ids: &[String]) -> Result<(), RemoteError> {
        write::mark_read(&self.0, ids)
    }
    fn move_items(
        &mut self,
        ids: &[String],
        from: &str,
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        write::move_items(&self.0, ids, from, to)
    }
    fn copy_items(
        &mut self,
        ids: &[String],
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        write::copy_items(&self.0, ids, to)
    }
    fn destroy(&mut self, ids: &[String]) -> Result<(), RemoteError> {
        write::destroy(&self.0, ids)
    }
    fn create_folder(&mut self, parent: Option<&str>, name: &str) -> Result<String, RemoteError> {
        folders::create_folder(&self.0, parent, name)
    }
    fn rename_folder(
        &mut self,
        id: &str,
        parent: Option<&str>,
        name: &str,
    ) -> Result<(), RemoteError> {
        folders::rename_folder(&self.0, id, parent, name)
    }
    fn delete_folder(&mut self, id: &str) -> Result<(), RemoteError> {
        folders::delete_folder(&self.0, id)
    }
    fn set_subscribed(&mut self, _id: &str, _subscribed: bool) -> Result<(), RemoteError> {
        Err(unsupported(
            "Gmail labels do not support folder subscriptions",
        ))
    }
    fn append(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        _received: Option<i64>,
    ) -> Result<String, RemoteError> {
        write::append(&self.0, folder, raw, flags)
    }
    fn append_replacing(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        _received: Option<i64>,
        replaces: &str,
    ) -> Result<(String, bool), RemoteError> {
        write::append_replacing(&self.0, folder, raw, flags, replaces)
    }
    fn submit(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        _sent_folder: Option<&str>,
    ) -> Result<(), RemoteError> {
        write::submit(&self.0, raw, envelope, None).map(|_| ())
    }
    fn submit_replacing(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        _sent_folder: Option<&str>,
        replaces: &str,
    ) -> Result<bool, RemoteError> {
        write::submit(&self.0, raw, envelope, Some(replaces))
    }
    fn set_mailbox_color(
        &mut self,
        id: &str,
        color: Option<&fluxmail_proto::MailboxColor>,
    ) -> Result<Option<fluxmail_proto::MailboxColor>, fluxmail_engine::Error> {
        folders::set_color(&self.0, id, color)
    }
    fn server_identities(&mut self) -> Result<Vec<fluxmail_engine::ServerIdentity>, RemoteError> {
        server_identities(&self.0)
    }
    fn rules(&mut self) -> Result<Vec<ServerRule>, RemoteError> {
        rules::rules(&self.0)
    }
    fn set_rules(&mut self, rules: &[ServerRule]) -> Result<Vec<ServerRule>, RemoteError> {
        rules::set_rules(&self.0, rules)
    }
    fn vacation(&mut self) -> Result<Vacation, RemoteError> {
        vacation::vacation(&self.0)
    }
    fn set_vacation(&mut self, vacation: &Vacation) -> Result<(), RemoteError> {
        vacation::set_vacation(&self.0, vacation)
    }
    fn search(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        sync::search(&self.0, folder, criteria, limit)
    }
    fn quota(&mut self) -> Result<Vec<Quota>, RemoteError> {
        Err(unsupported("Gmail REST does not expose storage quota"))
    }
    fn wait(&mut self, _timeout: Duration) -> Result<IdleOutcome, RemoteError> {
        Err(unsupported(
            "Gmail push requires a Google Cloud Pub/Sub subscription",
        ))
    }
    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        Some(self.0.interrupter())
    }
    fn close(&mut self) {
        self.0.close();
    }
}
