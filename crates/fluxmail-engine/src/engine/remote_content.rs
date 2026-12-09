//! Remote content: the senders and domains whose messages may load what
//! they fetch from the web, and the safe HTML a message body is shown as.

use fluxmail_proto::{EmailAddress, Event, MessageBody, MessageId, RemoteContentRule};

use super::Engine;
use crate::Error;
use crate::sanitize::{self, Remote};

impl Engine {
    /// The senders and domains that may load remote content.
    pub(super) fn remote_content_rules(&self) -> Result<Vec<RemoteContentRule>, Error> {
        Ok(self.shared.lock()?.remote_content_rules()?)
    }

    pub(super) fn allow_remote_content(&self, rule: RemoteContentRule) -> Result<(), Error> {
        let rule = normalized(rule)?;
        let mut storage = self.shared.lock()?;
        storage.put_remote_content_rule(&rule)?;
        storage.publish(Event::RemoteContentRulesChanged(
            storage.remote_content_rules()?,
        ));
        Ok(())
    }

    pub(super) fn revoke_remote_content(&self, rule: RemoteContentRule) -> Result<(), Error> {
        let rule = normalized(rule)?;
        let mut storage = self.shared.lock()?;
        if storage.delete_remote_content_rule(&rule)? {
            storage.publish(Event::RemoteContentRulesChanged(
                storage.remote_content_rules()?,
            ));
        }
        Ok(())
    }

    /// Fills in the body's safe HTML, with remote content kept for a sender
    /// the person allowed it for and counted and left out for any other.
    pub(super) fn protect_html(
        &self,
        message: MessageId,
        body: &mut MessageBody,
    ) -> Result<(), Error> {
        let Some(html) = body.html.as_deref() else {
            return Ok(());
        };
        let rules = self.shared.lock()?.remote_content_rules()?;
        let allowed = !rules.is_empty()
            && self
                .shared
                .lock()?
                .summaries(&[message])?
                .into_iter()
                .next()
                .and_then(|summary| summary.from)
                .is_some_and(|from| sanitize::allows(&rules, &from.address));
        let clean = sanitize::clean(
            html,
            if allowed {
                Remote::Allow
            } else {
                Remote::Block
            },
        );
        body.safe_html = Some(clean.html);
        body.blocked_remote = clean.blocked;
        body.remote_allowed = allowed;
        Ok(())
    }

    /// Sanitizes the message's HTML with remote HTTPS resources kept for a
    /// single view, without changing the persistent allow list.
    pub(super) fn remote_html(&self, message: MessageId) -> Result<Option<String>, Error> {
        let body = self.message_body(message)?;
        Ok(body
            .html
            .as_deref()
            .map(|html| sanitize::clean(html, Remote::Allow).html))
    }
}

/// The rule as storage keeps it: in lowercase, with an address or a domain
/// that is one.
fn normalized(rule: RemoteContentRule) -> Result<RemoteContentRule, Error> {
    match rule {
        RemoteContentRule::Sender(address) => {
            let address = EmailAddress::parse(&address).map_err(|error| {
                Error::InvalidRule(format!("{address:?} is no address: {error}"))
            })?;
            Ok(RemoteContentRule::Sender(address.as_str().to_lowercase()))
        }
        RemoteContentRule::Domain(domain) => {
            let domain = domain.trim().trim_end_matches('.').to_lowercase();
            EmailAddress::parse(&format!("a@{domain}"))
                .map_err(|_| Error::InvalidRule(format!("{domain:?} is no domain")))?;
            Ok(RemoteContentRule::Domain(domain))
        }
    }
}

#[cfg(test)]
mod tests;
