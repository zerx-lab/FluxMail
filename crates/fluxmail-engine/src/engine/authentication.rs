//! Who sent a message: its authentication results (DKIM, ARC, the receiving
//! server's report, DMARC) and the brand logo (BIMI) its author earned.
//!
//! The checks run in the host's [`MailAuth`](crate::MailAuth); this module
//! chooses what to check (the message's source), whom to believe (the
//! account's own mail infrastructure) and remembers answers for a while.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use fluxmail_proto::{
    Account, AuthVerdict, MessageAuthentication, MessageId, OAuthProvider, SenderLogo,
    ServerSettings, SpfVerdict,
};

use super::Engine;
use crate::Error;

/// How long a message's results are kept, in seconds. DNS records change,
/// so results are never kept for good.
const TTL: i64 = 600;
/// How many messages' results are kept.
const CAPACITY: usize = 128;

/// The authentication results computed lately, by message.
#[derive(Default)]
pub(crate) struct Cache(Mutex<HashMap<MessageId, (i64, MessageAuthentication)>>);

impl Cache {
    fn get(&self, id: MessageId, now: i64) -> Option<MessageAuthentication> {
        let entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (at, results) = entries.get(&id)?;
        (0..TTL)
            .contains(&now.saturating_sub(*at))
            .then(|| results.clone())
    }

    /// Keeps `results`, unless a lookup failed to answer: that may pass on
    /// a later try, so asking again must ask the network again.
    fn put(&self, id: MessageId, now: i64, results: &MessageAuthentication) {
        let unanswered = results
            .dkim
            .iter()
            .map(|signature| signature.result)
            .chain([results.arc.result, results.dmarc.result])
            .any(|verdict| verdict == AuthVerdict::TempError)
            || results
                .spf
                .as_ref()
                .is_some_and(|spf| spf.result == SpfVerdict::TempError);
        if unanswered {
            return;
        }
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if entries.len() >= CAPACITY {
            entries.retain(|_, (at, _)| (0..TTL).contains(&now.saturating_sub(*at)));
        }
        if entries.len() >= CAPACITY
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(id, _)| *id)
        {
            entries.remove(&oldest);
        }
        entries.insert(id, (now, results.clone()));
    }
}

impl Engine {
    /// How the message authenticates: computed from its source and DNS,
    /// kept for a few minutes.
    pub(super) fn message_authentication(
        &self,
        id: MessageId,
    ) -> Result<MessageAuthentication, Error> {
        let account = self.message_account(id)?;
        if let Some(results) = self.shared.authentications.get(id, self.shared.clock.now()) {
            return Ok(results);
        }
        let source = self.message_source(id)?;
        Ok(self.authenticate(id, &account, &source.raw))
    }

    /// The brand logo the message's author domain earned, if any.
    pub(super) fn sender_logo(&self, message: MessageId) -> Result<Option<SenderLogo>, Error> {
        let account = self.message_account(message)?;
        let source = self.message_source(message)?;
        let authentication = match self
            .shared
            .authentications
            .get(message, self.shared.clock.now())
        {
            Some(results) => results,
            None => self.authenticate(message, &account, &source.raw),
        };
        Ok(self
            .shared
            .mail_auth
            .sender_logo(&source.raw, &authentication)?)
    }

    fn authenticate(&self, id: MessageId, account: &Account, raw: &[u8]) -> MessageAuthentication {
        let results = self
            .shared
            .mail_auth
            .authenticate(raw, &receiving_hosts(account));
        self.shared
            .authentications
            .put(id, self.shared.clock.now(), &results);
        results
    }

    /// The account the stored message belongs to.
    fn message_account(&self, id: MessageId) -> Result<Account, Error> {
        let storage = self.shared.lock()?;
        let location = storage
            .message_location(id)?
            .ok_or(Error::MessageNotFound(id))?;
        storage
            .account(location.account)?
            .ok_or(Error::AccountNotFound(location.account))
    }
}

/// The hosts of the account's own mail infrastructure, which decide whose
/// `Authentication-Results` the engine believes: the server the account
/// reads mail from, the domains of the provider it signs in to, and the
/// domain of its address. The outgoing server is left out: it relays the
/// account's mail, it does not receive it.
pub(super) fn receiving_hosts(account: &Account) -> Vec<String> {
    let mut hosts = Vec::new();
    if let Some((_, domain)) = account.address.as_str().rsplit_once('@') {
        hosts.push(domain.to_owned());
    }
    let Some(settings) = &account.settings else {
        return hosts;
    };
    match settings {
        ServerSettings::Imap(imap) => hosts.push(imap.incoming.host.clone()),
        ServerSettings::Pop3(pop3) => hosts.push(pop3.incoming.host.clone()),
        ServerSettings::Jmap(jmap) => hosts.extend(url_host(&jmap.session_url)),
        ServerSettings::Graph(_) | ServerSettings::Gmail(_) => {}
    }
    if let fluxmail_proto::Auth::OAuth2(provider) = settings.auth() {
        let domains: &[&str] = match &provider {
            OAuthProvider::Google => &["google.com", "gmail.com"],
            OAuthProvider::Microsoft => &["outlook.com", "office365.com", "microsoft.com"],
            // AOL runs on Yahoo's mail servers.
            OAuthProvider::Yahoo | OAuthProvider::Aol => &["yahoo.com", "aol.com"],
            OAuthProvider::Yandex => &["yandex.ru", "yandex.net", "yandex.com"],
            OAuthProvider::Fastmail => &["fastmail.com", "messagingengine.com"],
            // Its mail server is the account's own endpoint, named above.
            OAuthProvider::Custom(_) => &[],
        };
        hosts.extend(domains.iter().map(|domain| (*domain).to_owned()));
    }
    hosts
}

/// The host of an `https://` URL, without credentials and port.
fn url_host(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if host.starts_with('[') {
        // An address literal ends at its closing bracket; a port follows it.
        let end = host.find(']')?;
        host.get(..=end)?
    } else {
        host.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_owned())
}

#[cfg(test)]
mod tests;
