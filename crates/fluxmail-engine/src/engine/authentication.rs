//! Who sent a message: its authentication results (DKIM, ARC, the receiving
//! server's report, DMARC) and the brand logo (BIMI) its author earned.
//!
//! The checks run in the host's [`MailAuth`](crate::MailAuth); this module
//! chooses what to check (the message's source), whom to believe (the
//! account's own mail infrastructure) and remembers answers for a while.
//!
//! A logo a message earned is kept for its author domain, and the domain's
//! other mail shows it too (junk aside, which the app leaves out). A
//! message that passed DMARC without earning one means the domain shows
//! none; one that did not pass may be forged and changes nothing.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use fluxmail_proto::{
    Account, AccountId, AuthVerdict, DomainLogo, Event, JunkState, MailboxRole,
    MessageAuthentication, MessageId, MessageSummary, OAuthProvider, SenderLogo, ServerSettings,
    SpfVerdict, author_domain,
};

use super::Engine;
use crate::shared::Shared;
use crate::{Error, MessageLocation, SenderLogoRecord, Storage};

/// How long what a domain showed holds before its mail is checked again,
/// in seconds.
const LOGO_RECHECK: i64 = 24 * 60 * 60;
/// How many sender domains one round's arrivals check at most.
const LOGO_DOMAINS_PER_ROUND: usize = 8;
/// The largest arrival read from the server to learn its domain's logo, in
/// bytes.
const LOGO_SOURCE_LIMIT: u32 = 512 * 1024;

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
        let _scope = self.shared.network.enter(account.id);
        let source = self.message_source(id)?;
        authenticate(&self.shared, id, &account, &source.raw)
    }

    /// The brand logo the message's author domain earned, if any; what it
    /// says of the domain is kept.
    pub(super) fn sender_logo(&self, message: MessageId) -> Result<Option<SenderLogo>, Error> {
        let account = self.message_account(message)?;
        let domain = self
            .shared
            .lock()?
            .summaries(&[message])?
            .first()
            .and_then(|summary| summary.from.as_ref())
            .and_then(|from| author_domain(&from.address));
        let _scope = self.shared.network.enter(account.id);
        let source = self.message_source(message)?;
        let authentication = authentication_of(&self.shared, message, &account, &source.raw)?;
        let logo = self
            .shared
            .mail_auth
            .sender_logo(&source.raw, &authentication)?;
        let Some(domain) = domain.filter(|domain| speaks_for(&authentication, domain)) else {
            return Ok(None);
        };
        remember_logo(&self.shared, &domain, &authentication, logo.clone())?;
        Ok(logo)
    }

    /// Every domain's logo that is known, by domain.
    pub(super) fn sender_logos(&self) -> Result<Vec<DomainLogo>, Error> {
        Ok(self
            .shared
            .lock()?
            .sender_logos()?
            .into_iter()
            .filter_map(|record| {
                Some(DomainLogo {
                    logo: record.logo?,
                    domain: record.domain,
                })
            })
            .collect())
    }

    /// Learns the logo of the message's author domain from it, unless the
    /// domain was checked lately, the message is junk or names no sender.
    pub(super) fn check_sender_logo(&self, message: MessageId) -> Result<(), Error> {
        let now = self.shared.clock.now();
        let domain = {
            let storage = self.shared.lock()?;
            let summary = storage
                .summaries(&[message])?
                .into_iter()
                .next()
                .ok_or(Error::MessageNotFound(message))?;
            due_domain(&*storage, &summary, now)?
        };
        let Some(domain) = domain else {
            return Ok(());
        };
        let account = self.message_account(message)?;
        let _scope = self.shared.network.enter(account.id);
        let source = self.message_source(message)?;
        let authentication = authentication_of(&self.shared, message, &account, &source.raw)?;
        let logo = self
            .shared
            .mail_auth
            .sender_logo(&source.raw, &authentication)?;
        remember_logo(&self.shared, &domain, &authentication, logo)
    }

    /// The account the stored message belongs to.
    pub(super) fn message_account(&self, id: MessageId) -> Result<Account, Error> {
        let storage = self.shared.lock()?;
        let location = storage
            .message_location(id)?
            .ok_or(Error::MessageNotFound(id))?;
        storage
            .account(location.account)?
            .ok_or(Error::AccountNotFound(location.account))
    }
}

/// The message's results: those kept, else computed now.
fn authentication_of(
    shared: &Shared,
    id: MessageId,
    account: &Account,
    raw: &[u8],
) -> Result<MessageAuthentication, Error> {
    match shared.authentications.get(id, shared.clock.now()) {
        Some(results) => Ok(results),
        None => authenticate(shared, id, account, raw),
    }
}

fn authenticate(
    shared: &Shared,
    id: MessageId,
    account: &Account,
    raw: &[u8],
) -> Result<MessageAuthentication, Error> {
    let arrived_at = arrival(shared, id)?;
    let results = shared
        .mail_auth
        .authenticate(raw, &receiving_hosts(account), arrived_at);
    shared.authentications.put(id, shared.clock.now(), &results);
    Ok(results)
}

/// When the account's server took the message in, if the server said.
pub(super) fn arrival(shared: &Shared, id: MessageId) -> Result<Option<i64>, Error> {
    Ok(shared
        .lock()?
        .message_location(id)?
        .and_then(|location| location.arrived))
}

/// The author domain of `summary` when its logo is worth checking now: the
/// message is no junk and the domain was not checked within
/// [`LOGO_RECHECK`].
fn due_domain(
    storage: &dyn Storage,
    summary: &MessageSummary,
    now: i64,
) -> Result<Option<String>, Error> {
    if summary.junk_state() == JunkState::Junk
        || storage
            .mailbox(summary.mailbox)?
            .is_some_and(|stored| stored.mailbox.role == MailboxRole::Junk)
    {
        return Ok(None);
    }
    let Some(domain) = summary
        .from
        .as_ref()
        .and_then(|from| author_domain(&from.address))
    else {
        return Ok(None);
    };
    let fresh = storage
        .sender_logo(&domain)?
        .is_some_and(|record| (0..LOGO_RECHECK).contains(&now.saturating_sub(record.checked_at)));
    Ok((!fresh).then_some(domain))
}

/// Whether the results are about mail of `domain`, the author's domain as the
/// list shows it. The checks read the author from the message itself, and a
/// forger may write one that is read in two ways.
fn speaks_for(authentication: &MessageAuthentication, domain: &str) -> bool {
    authentication
        .dmarc
        .from_domain
        .as_deref()
        .is_some_and(|checked| checked.eq_ignore_ascii_case(domain.trim_end_matches('.')))
}

/// Keeps what a checked message of `domain` says of the domain's logo:
/// `found` is the logo the message earned. A message that turned out to be of
/// another domain says nothing. Tells the subscribers when what the domain
/// shows changed.
fn remember_logo(
    shared: &Shared,
    domain: &str,
    authentication: &MessageAuthentication,
    found: Option<SenderLogo>,
) -> Result<(), Error> {
    if !speaks_for(authentication, domain) {
        return Ok(());
    }
    let mut storage = shared.lock()?;
    let previous = storage.sender_logo(domain)?.and_then(|record| record.logo);
    let logo = match found {
        Some(logo) => Some(logo),
        None if authentication.dmarc.result == AuthVerdict::Pass
            && !authentication.dmarc.unsigned_tail =>
        {
            None
        }
        None => previous.clone(),
    };
    storage.put_sender_logo(&SenderLogoRecord {
        domain: domain.to_owned(),
        logo: logo.clone(),
        checked_at: shared.clock.now(),
    })?;
    if logo != previous {
        storage.publish(Event::SenderLogoChanged {
            domain: domain.to_owned(),
            logo,
        });
    }
    Ok(())
}

/// Reads a message the account has not stored whole from its server.
pub(crate) type Source<'a> = dyn FnMut(MessageId, MessageLocation) -> Result<Vec<u8>, Error> + 'a;

/// An arrival whose domain's logo is to be learned from it.
struct Pick {
    domain: String,
    id: MessageId,
    /// The message as stored, else where to read it on the server.
    raw: Result<Vec<u8>, MessageLocation>,
}

/// Learns the logos of the domains that sent `arrivals`, mail that just
/// arrived in `account`: one message of each domain that is due (see
/// [`due_domain`]), [`LOGO_DOMAINS_PER_ROUND`] domains at most. A message
/// that is not stored whole is read through `source` when it is no larger
/// than [`LOGO_SOURCE_LIMIT`]. A lookup that fails is logged and asked
/// again with the domain's next mail.
pub(crate) fn learn_arrivals(
    shared: &Shared,
    account: AccountId,
    arrivals: &[MessageId],
    source: &mut Source<'_>,
) -> Result<(), Error> {
    let now = shared.clock.now();
    let (record, picked) = {
        let storage = shared.lock()?;
        let Some(record) = storage.account(account)? else {
            return Ok(());
        };
        let mut picked: Vec<Pick> = Vec::new();
        for summary in storage.summaries(arrivals)? {
            if picked.len() >= LOGO_DOMAINS_PER_ROUND {
                break;
            }
            let Some(domain) = due_domain(&*storage, &summary, now)? else {
                continue;
            };
            if picked.iter().any(|pick| pick.domain == domain) {
                continue;
            }
            let raw = match storage.message_body(summary.id)? {
                Some(raw) => Ok(raw),
                None if summary.size > LOGO_SOURCE_LIMIT => continue,
                None => match storage.message_location(summary.id)? {
                    Some(location) => Err(location),
                    None => continue,
                },
            };
            picked.push(Pick {
                domain,
                id: summary.id,
                raw,
            });
        }
        (record, picked)
    };
    for Pick { domain, id, raw } in picked {
        let raw = match raw.or_else(|location| source(id, location)) {
            Ok(raw) => raw,
            Err(Error::SyncStopped) => return Err(Error::SyncStopped),
            Err(error) => {
                log::info!(
                    "account {account}: cannot read message {id} for the logo of {domain}: {error}"
                );
                continue;
            }
        };
        let authentication = authenticate(shared, id, &record, &raw)?;
        match shared.mail_auth.sender_logo(&raw, &authentication) {
            Ok(logo) => remember_logo(shared, &domain, &authentication, logo)?,
            Err(error) => log::info!("cannot look up the logo of {domain}: {error}"),
        }
    }
    Ok(())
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
