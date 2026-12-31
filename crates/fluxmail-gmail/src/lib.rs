//! Gmail REST v1 sessions for the engine's object-store driver.

mod batch;
mod contacts;
mod failures;
#[cfg(test)]
mod fake;
mod folders;
mod http;
mod message;
mod push;
mod quota;
mod rules;
mod sync;
mod sync_cache;
#[cfg(test)]
mod tests;
mod upload;
mod vacation;
mod write;

use contacts::ContactSession;
use failures::Failures;
use fluxmail_engine::{
    AddressBookSession, ArchivePage, BackfillPage, Clock, Delta, Envelope, IdleOutcome, Interrupt,
    Login, Lookup, PubSub, RemoteEdit, RemoteError, RemoteErrorKind, RemoteFolder, RemoteItem,
    SearchHits, ServerRule, StoreConnector, StoreFeatures, StoreSession, SystemClock,
};
use fluxmail_net::Network;
use fluxmail_proto::{
    Identity, MessageBody, MessageFlags, MessageId, Quota, SearchCriteria, Vacation,
};
use http::{Http, unsupported};
use push::{PUBSUB_API, Push};
use quota::Accounts;
use serde::Deserialize;
use std::{sync::Arc, time::Duration};

/// Gmail's limit on a message sent or stored through the upload endpoints:
/// 35 MB of RFC 822 text.
const MAX_UPLOAD: u64 = 35 * 1024 * 1024;

/// Connects to the Gmail mailbox owned by the signed-in Google user.
/// Connections go through the [`Network`] it is given: its proxy, trusted
/// certificate authorities and pins. Push notifications, and asking again
/// for messages Gmail failed to give, are timed by the [`Clock`] it is given.
pub struct GmailConnector {
    network: Network,
    clock: Arc<dyn Clock>,
    accounts: Accounts,
}

impl std::fmt::Debug for GmailConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GmailConnector")
            .field("network", &self.network)
            .finish_non_exhaustive()
    }
}

impl GmailConnector {
    pub fn new(network: Network) -> Self {
        Self::with_clock(network, Arc::new(SystemClock))
    }

    /// A connector whose sessions read the time from `clock`: it tells when
    /// a watch of Gmail's push is due for renewal, and when to ask again for
    /// a message Gmail failed to give.
    pub fn with_clock(network: Network, clock: Arc<dyn Clock>) -> Self {
        Self {
            network,
            clock,
            accounts: Accounts::default(),
        }
    }

    fn http(&self, login: &Login<'_>) -> Result<Http, RemoteError> {
        let http = self.http_at(login, "https://gmail.googleapis.com/gmail/v1/users/me")?;
        Ok(http.with_budget(self.accounts.budget(login.username)))
    }

    fn session(&self, login: &Login<'_>) -> Result<Session, RemoteError> {
        Session::open(
            self.http(login)?,
            login.username,
            Arc::clone(&self.clock),
            self.accounts.failures(login.username),
        )
    }

    /// A client for the Google API rooted at `api`, signed in as `login`.
    fn http_at(&self, login: &Login<'_>, api: &str) -> Result<Http, RemoteError> {
        let Some(token) = login.credential.bearer() else {
            return Err(auth_error("Gmail requires a Google OAuth access token"));
        };
        if token.is_empty() {
            return Err(auth_error("the Gmail access token is empty"));
        }
        Ok(Http::new(&self.network, api, token, true))
    }
}

impl StoreConnector for GmailConnector {
    fn connect(
        &self,
        _endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        Ok(Box::new(self.session(login)?))
    }

    fn connect_pubsub(
        &self,
        _endpoint: &str,
        login: &Login<'_>,
        pubsub: &PubSub<'_>,
    ) -> Result<Box<dyn StoreSession>, RemoteError> {
        let push = Push::new(
            pubsub.topic,
            pubsub.subscription,
            PUBSUB_API,
            login.username,
            Arc::clone(&self.clock),
        );
        Ok(Box::new(self.session(login)?.pushing(push)))
    }

    fn address_book(
        &self,
        _endpoint: &str,
        login: &Login<'_>,
    ) -> Result<Box<dyn AddressBookSession>, RemoteError> {
        Ok(Box::new(ContactSession::new(
            self.http_at(login, contacts::PEOPLE_API)?,
        )))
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

/// Writes the name, reply-to address and signature of the send-as address
/// `identity` is bound to. The HTML signature is what Gmail keeps; an
/// identity with a plain-text signature only gets it as HTML.
fn update_identity(http: &Http, identity: &Identity) -> Result<(), RemoteError> {
    let Some(address) = identity.remote_id.as_deref() else {
        return Err(unsupported("the identity is not a Gmail send-as address"));
    };
    let signature = identity
        .signature_html
        .clone()
        .unwrap_or_else(|| html_signature(&identity.signature));
    let mut fields = serde_json::json!({
        "displayName": identity.name,
        // An empty address takes the Reply-To header away.
        "replyToAddress": identity.reply_to.as_ref().map_or("", |reply_to| reply_to.as_str()),
        "signature": signature,
    });
    // Gmail takes only `true` here: the default moves to this address.
    if identity.is_default
        && let Some(map) = fields.as_object_mut()
    {
        map.insert("isDefault".to_owned(), serde_json::Value::Bool(true));
    }
    http.patch::<serde_json::Value>(
        &format!("/settings/sendAs/{}", http::segment(address)),
        &fields,
    )
    .map(|_| ())
}

/// A plain-text signature as the HTML Gmail keeps: escaped, with a `<br>`
/// at each line break.
fn html_signature(text: &str) -> String {
    let mut html = String::with_capacity(text.len());
    for (index, line) in text.lines().enumerate() {
        if index > 0 {
            html.push_str("<br>");
        }
        for ch in line.chars() {
            match ch {
                '&' => html.push_str("&amp;"),
                '<' => html.push_str("&lt;"),
                '>' => html.push_str("&gt;"),
                '"' => html.push_str("&quot;"),
                '\'' => html.push_str("&#39;"),
                _ => html.push(ch),
            }
        }
    }
    html
}

struct Session {
    http: Http,
    sync_cache: sync_cache::SyncCache,
    /// Where the account's push notifications come from, when it names a
    /// Pub/Sub subscription.
    push: Option<Push>,
}

impl Session {
    fn new(http: Http) -> Self {
        Self {
            http,
            sync_cache: sync_cache::SyncCache::default(),
            push: None,
        }
    }

    fn open(
        http: Http,
        username: &str,
        clock: Arc<dyn Clock>,
        failures: Arc<Failures>,
    ) -> Result<Self, RemoteError> {
        #[derive(Deserialize)]
        struct Profile {
            #[serde(rename = "emailAddress")]
            address: String,
        }
        let profile: Profile = http.get("/profile?fields=emailAddress")?;
        if !same_mailbox(&profile.address, username) {
            return Err(auth_error("Google authorized a different Gmail mailbox"));
        }
        Ok(Self {
            sync_cache: sync_cache::SyncCache::new(clock, failures),
            ..Self::new(http)
        })
    }

    fn pushing(mut self, push: Push) -> Self {
        self.push = Some(push);
        self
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
            push: self.push.is_some(),
            max_upload: Some(MAX_UPLOAD),
            rules: true,
            vacation: true,
            ..StoreFeatures::default()
        }
    }
    fn begin_sync_round(&mut self) {
        self.sync_cache.begin();
    }
    fn end_sync_round(&mut self) {
        self.sync_cache.end();
    }
    fn take_incomplete(&mut self) -> bool {
        self.sync_cache.take_incomplete()
    }
    fn take_sync_error(&mut self) -> Option<RemoteError> {
        self.sync_cache.take_sync_error()
    }
    fn folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        let (folders, labels) = self
            .http
            .background(|| folders::folders_and_labels(&self.http))?;
        self.sync_cache.set_user_labels(labels);
        Ok(folders)
    }
    fn changes(
        &mut self,
        folder: &str,
        state: Option<&str>,
        limit: u32,
    ) -> Result<Delta, RemoteError> {
        self.http
            .background(|| sync::changes(&self.http, &mut self.sync_cache, folder, state, limit))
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
        self.sync_cache.invalidate_messages();
        self.http
            .background(|| sync::older(&self.http, &mut self.sync_cache, folder, boundary, count))
    }
    fn archive_total(&mut self, folder: &str) -> Result<Option<u32>, RemoteError> {
        self.http
            .background(|| sync::count_with_files(&self.http, folder))
            .map(Some)
    }

    fn archive_page(
        &mut self,
        folder: &str,
        until: Option<i64>,
        skip: u32,
        count: u32,
    ) -> Result<ArchivePage, RemoteError> {
        self.http
            .background(|| sync::archive_page(&self.http, folder, until, skip, count))
    }

    fn items(&mut self, folder: &str, ids: &[&str]) -> Result<Vec<Lookup>, RemoteError> {
        self.http
            .background(|| sync::items(&self.http, self.sync_cache.user_labels(), folder, ids))
    }
    fn find_message(
        &mut self,
        folder: &str,
        message_id: &str,
        _received: i64,
    ) -> Result<Option<String>, RemoteError> {
        sync::find_message(&self.http, folder, message_id)
    }
    fn thread(&mut self, id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
        self.sync_cache.invalidate_messages();
        message::thread(&self.http, id, self.sync_cache.user_labels())
    }
    fn fetch_raw(&mut self, id: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        message::fetch_raw(&self.http, id)
    }
    fn fetch_body(
        &mut self,
        id: &str,
        message: MessageId,
    ) -> Result<Option<MessageBody>, RemoteError> {
        message::fetch_body(&self.http, id, message)
    }
    fn fetch_part(&mut self, id: &str, part: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        message::fetch_part(&self.http, id, part)
    }
    fn set_flags(&mut self, changes: &[RemoteEdit]) -> Result<(), RemoteError> {
        self.sync_cache.invalidate();
        if let Some(labels) = write::set_flags(&self.http, changes)? {
            self.sync_cache.set_user_labels(labels);
        }
        Ok(())
    }
    fn unread_ids(&mut self, folder: &str, before: i64) -> Result<Vec<String>, RemoteError> {
        sync::unread_ids(&self.http, folder, before)
    }
    fn list_ids(
        &mut self,
        folder: &str,
        criteria: &SearchCriteria,
        page: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), RemoteError> {
        sync::list_ids(&self.http, folder, criteria, page)
    }
    fn mark_read(&mut self, ids: &[String]) -> Result<(), RemoteError> {
        self.sync_cache.invalidate();
        write::mark_read(&self.http, ids)
    }
    fn move_items(
        &mut self,
        ids: &[String],
        from: &str,
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        self.sync_cache.invalidate();
        write::move_items(&self.http, ids, from, to)
    }
    fn copy_items(
        &mut self,
        ids: &[String],
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        self.sync_cache.invalidate();
        write::copy_items(&self.http, ids, to)
    }
    fn destroy(&mut self, ids: &[String], folder: &str) -> Result<Vec<String>, RemoteError> {
        self.sync_cache.invalidate();
        write::destroy(&self.http, ids, folder)
    }
    fn create_folder(
        &mut self,
        parent: Option<&str>,
        name: &str,
        _role: Option<fluxmail_proto::MailboxRole>,
    ) -> Result<String, RemoteError> {
        folders::create_folder(&self.http, parent, name)
    }
    fn rename_folder(
        &mut self,
        id: &str,
        parent: Option<&str>,
        name: &str,
    ) -> Result<(), RemoteError> {
        folders::rename_folder(&self.http, id, parent, name)
    }
    fn delete_folder(&mut self, id: &str) -> Result<(), RemoteError> {
        self.sync_cache.invalidate();
        folders::delete_folder(&self.http, id)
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
        received: Option<i64>,
    ) -> Result<String, RemoteError> {
        self.sync_cache.invalidate();
        write::append(&self.http, folder, raw, flags, received)
    }
    fn append_replacing(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
        replaces: &str,
    ) -> Result<(String, bool), RemoteError> {
        self.sync_cache.invalidate();
        write::append_replacing(&self.http, folder, raw, flags, received, replaces)
    }
    fn submit(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        _sent_folder: Option<&str>,
    ) -> Result<(), RemoteError> {
        self.sync_cache.invalidate();
        write::submit(&self.http, raw, envelope, None).map(|_| ())
    }
    fn submit_replacing(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        _sent_folder: Option<&str>,
        replaces: &str,
    ) -> Result<bool, RemoteError> {
        self.sync_cache.invalidate();
        write::submit(&self.http, raw, envelope, Some(replaces))
    }
    fn set_mailbox_color(
        &mut self,
        id: &str,
        color: Option<&fluxmail_proto::MailboxColor>,
    ) -> Result<Option<fluxmail_proto::MailboxColor>, fluxmail_engine::Error> {
        folders::set_color(&self.http, id, color)
    }
    fn server_identities(&mut self) -> Result<Vec<fluxmail_engine::ServerIdentity>, RemoteError> {
        server_identities(&self.http)
    }
    fn update_identity(&mut self, identity: &Identity) -> Result<(), RemoteError> {
        update_identity(&self.http, identity)
    }
    fn rules(&mut self) -> Result<Vec<ServerRule>, RemoteError> {
        rules::rules(&self.http)
    }
    fn set_rules(&mut self, rules: &[ServerRule]) -> Result<Vec<ServerRule>, RemoteError> {
        rules::set_rules(&self.http, rules)
    }
    fn vacation(&mut self) -> Result<Vacation, RemoteError> {
        vacation::vacation(&self.http)
    }
    fn set_vacation(&mut self, vacation: &Vacation) -> Result<(), RemoteError> {
        vacation::set_vacation(&self.http, vacation)
    }
    fn search(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        self.search_hits_while(folder, criteria, limit, &|| true)
            .map(|hits| hits.items)
    }
    fn search_hits_while(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
        waiting: &dyn Fn() -> bool,
    ) -> Result<SearchHits, RemoteError> {
        self.sync_cache.invalidate_messages();
        let items = self.http.search(|| {
            sync::search(
                &self.http,
                &mut self.sync_cache,
                folder,
                criteria,
                limit,
                waiting,
            )
        })?;
        Ok(SearchHits {
            items,
            snippets: Vec::new(),
        })
    }
    fn quota(&mut self) -> Result<Vec<Quota>, RemoteError> {
        Err(unsupported("Gmail REST does not expose storage quota"))
    }
    fn wait(&mut self, timeout: Duration) -> Result<IdleOutcome, RemoteError> {
        match &mut self.push {
            Some(push) => self.http.background(|| push.wait(&self.http, timeout)),
            None => Err(unsupported(
                "Gmail push requires a Google Cloud Pub/Sub subscription",
            )),
        }
    }
    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        Some(self.http.interrupter())
    }
    fn close(&mut self) {
        self.http.close();
    }
}
