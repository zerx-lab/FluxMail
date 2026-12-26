//! Remote content: the senders and domains whose messages may load what
//! they fetch from the web, and the safe HTML a message body is shown as.

use fluxmail_proto::{
    CryptoScheme, EmailAddress, Event, JunkState, MailboxRole, MessageBody, MessageId,
    MessageSummary, RemoteContentRule,
};

use super::Engine;
use crate::sanitize;
use crate::{Error, Storage};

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
    /// the person allowed it for and left out for any other. Junk and
    /// phishing mail can carry any sender's name, so no rule covers it. Nor
    /// one with encrypted content: whoever sent it need not have written what
    /// the person's key opened, and loads must not tell them anything of it.
    pub(super) fn protect_html(
        &self,
        message: MessageId,
        body: &mut MessageBody,
    ) -> Result<(), Error> {
        let Some(html) = body.html.as_deref() else {
            return Ok(());
        };
        let encrypted = body
            .security
            .as_ref()
            .is_some_and(|security| security.encrypted);
        let allowed = !encrypted && {
            let storage = self.shared.lock()?;
            let rules = storage.remote_content_rules()?;
            !rules.is_empty()
                && match storage.summaries(&[message])?.first() {
                    Some(summary) => {
                        summary
                            .from
                            .as_ref()
                            .is_some_and(|from| sanitize::allows(&rules, &from.address))
                            && !distrusted(&*storage, summary)?
                    }
                    None => false,
                }
        };
        let clean = sanitize::clean(html, sanitize::remote_mode(allowed, false));
        body.safe_html = Some(clean.html);
        body.blocked_remote = clean.blocked;
        (body.loadable_remote, body.unloadable_remote) = if may_be_altered(body) {
            (0, clean.loadable.saturating_add(clean.unloadable))
        } else {
            (clean.loadable, clean.unloadable)
        };
        body.remote_allowed = allowed;
        Ok(())
    }

    /// Sanitizes the message's HTML with remote HTTPS resources kept for a
    /// single view, without changing the persistent allow list. They stay
    /// out of a message somebody may have altered under its encryption.
    pub(super) fn remote_html(&self, message: MessageId) -> Result<Option<String>, Error> {
        let body = self.message_body(message)?;
        let once = !may_be_altered(&body);
        Ok(body.html.as_deref().map(|html| {
            sanitize::clean(html, sanitize::remote_mode(body.remote_allowed, once)).html
        }))
    }
}

/// Whether somebody without the key may have put markup around the encrypted
/// text, inside the part it is in: S/MIME content is mostly encrypted with
/// AES-CBC, which does not show a change (RFC 8551 section 6). A URL of such
/// a part can hold the text. OpenPGP content is only opened intact.
fn may_be_altered(body: &MessageBody) -> bool {
    body.security
        .as_ref()
        .is_some_and(|security| security.encrypted && security.scheme == CryptoScheme::Smime)
}

/// Whether the message is marked as phishing or junk, or lies in a junk
/// folder.
fn distrusted(storage: &dyn Storage, summary: &MessageSummary) -> Result<bool, Error> {
    Ok(summary.phishing()
        || summary.junk_state() == JunkState::Junk
        || storage
            .mailbox(summary.mailbox)?
            .is_some_and(|stored| stored.mailbox.role == MailboxRole::Junk))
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
