//! Sharing mailboxes: access control lists (RFC 4314) on an IMAP account's
//! mailboxes, and the same through a JMAP server's principals (RFC 9670),
//! who else may read, write or administer a shared mailbox.
//!
//! These go to the server at once and are never queued: a list is somebody
//! else's access to the mail, so the person must see the server's answer.

use fluxmail_proto::{
    AccountId, AclEntry, AclRights, JmapAccount, MailboxId, ServerSettings, SharingPrincipal,
};

use super::Engine;
use crate::Error;
use crate::driver::{self, Capability, Request};
use crate::ops;

/// The longest identifier accepted, counted in Unicode scalar values.
const MAX_IDENTIFIER_CHARS: usize = 255;

/// An identifier as the server takes it: a user name, a group, `anyone`,
/// optionally with the `-` of a negative entry. Free of control characters,
/// which no quoted string of the protocol carries.
fn identifier(raw: &str) -> Result<&str, Error> {
    let bad = raw.is_empty()
        || raw == "-"
        || raw.chars().count() > MAX_IDENTIFIER_CHARS
        || raw.chars().any(char::is_control);
    if bad {
        return Err(Error::InvalidAcl(format!(
            "{raw:?} is not an identifier an access list can name"
        )));
    }
    Ok(raw)
}

/// Rights as RFC 4314 writes them: letters and digits, with a leading `+`
/// or `-` to add or remove just those. Empty rights (nothing at all) are
/// valid only as a replacement.
fn rights(raw: &str) -> Result<&str, Error> {
    let letters = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    let modifier = letters.len() != raw.len();
    let bad = letters
        .chars()
        .any(|ch| !(ch.is_ascii_lowercase() || ch.is_ascii_digit()))
        || (modifier && letters.is_empty());
    if bad {
        return Err(Error::InvalidAcl(format!(
            "{raw:?} is not a list of access rights (letters, with an optional leading + or -)"
        )));
    }
    Ok(raw)
}

impl Engine {
    /// The server name of `mailbox`, once the account's protocol has access
    /// lists and the mailbox exists on its server.
    fn acl_target(&self, account: AccountId, mailbox: MailboxId) -> Result<String, Error> {
        let storage = self.shared.lock()?;
        let row = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        let settings = row.settings.ok_or(Error::AccountNotConfigured(account))?;
        if let Some(refusal) = driver::lacks(&settings, Capability::Acl) {
            return Err(refusal);
        }
        let stored = storage
            .mailbox(mailbox)?
            .ok_or(Error::MailboxNotFound(mailbox))?;
        if stored.mailbox.account != account {
            return Err(Error::CrossAccount);
        }
        if stored.local || ops::is_placeholder(&stored.remote) {
            return Err(Error::MailboxBusy(mailbox));
        }
        Ok(stored.remote)
    }

    fn settings_of(&self, account: AccountId) -> Result<ServerSettings, Error> {
        self.shared
            .lock()?
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
            .settings
            .ok_or(Error::AccountNotConfigured(account))
    }

    /// The mail accounts of the JMAP server `account` is signed in to.
    pub(super) fn jmap_accounts(&self, account: AccountId) -> Result<Vec<JmapAccount>, Error> {
        let settings = self.settings_of(account)?;
        driver::session_accounts(&self.shared, account, &settings)
    }

    pub(super) fn jmap_opened_account(&self, account: AccountId) -> Result<Option<String>, Error> {
        let storage = self.shared.lock()?;
        let settings = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?
            .settings
            .ok_or(Error::AccountNotConfigured(account))?;
        let ServerSettings::Jmap(settings) = settings else {
            return Err(Error::Remote(crate::RemoteError::new(
                crate::RemoteErrorKind::Unsupported,
                "this account has no JMAP mailbox",
            )));
        };
        driver::jmap::selected(&*storage, account, &settings)
    }

    /// The principals a mailbox of `account` can be shared with.
    pub(super) fn sharing_principals(
        &self,
        account: AccountId,
    ) -> Result<Vec<SharingPrincipal>, Error> {
        if let Some(refusal) = driver::lacks(&self.settings_of(account)?, Capability::Acl) {
            return Err(refusal);
        }
        self.shared.ask(account, Request::Principals)?.principals()
    }

    /// The access list of `mailbox`, as its server has it.
    pub(super) fn mailbox_acl(
        &self,
        account: AccountId,
        mailbox: MailboxId,
    ) -> Result<Vec<AclEntry>, Error> {
        let remote = self.acl_target(account, mailbox)?;
        self.shared.ask(account, Request::Acl { remote })?.acl()
    }

    /// What the server lets `identifier` have in `mailbox`.
    pub(super) fn mailbox_acl_rights(
        &self,
        account: AccountId,
        mailbox: MailboxId,
        who: &str,
    ) -> Result<AclRights, Error> {
        let who = identifier(who)?.to_owned();
        let remote = self.acl_target(account, mailbox)?;
        self.shared
            .ask(
                account,
                Request::AclRights {
                    remote,
                    identifier: who,
                },
            )?
            .acl_rights()
    }

    /// Gives `who` the `granted` rights in `mailbox`.
    pub(super) fn set_mailbox_acl(
        &self,
        account: AccountId,
        mailbox: MailboxId,
        who: &str,
        granted: &str,
    ) -> Result<(), Error> {
        let who = identifier(who)?.to_owned();
        let granted = rights(granted)?.to_owned();
        let remote = self.acl_target(account, mailbox)?;
        self.shared
            .ask(
                account,
                Request::SetAcl {
                    remote,
                    identifier: who,
                    rights: granted,
                },
            )
            .map(drop)
    }

    /// Removes the entry of `who` from the list of `mailbox`.
    pub(super) fn delete_mailbox_acl(
        &self,
        account: AccountId,
        mailbox: MailboxId,
        who: &str,
    ) -> Result<(), Error> {
        let who = identifier(who)?.to_owned();
        let remote = self.acl_target(account, mailbox)?;
        self.shared
            .ask(
                account,
                Request::DeleteAcl {
                    remote,
                    identifier: who,
                },
            )
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::{identifier, rights};

    #[test]
    fn identifiers_and_rights_that_would_break_the_command_are_refused() {
        for good in ["bob", "-bob", "anyone", "$staff"] {
            assert!(identifier(good).is_ok(), "{good}");
        }
        for bad in ["", "-", "bo\r\nb", "bo\0b"] {
            assert!(identifier(bad).is_err(), "{bad:?}");
        }
        for good in ["lrs", "+lrs", "-w", "", "lr0"] {
            assert!(rights(good).is_ok(), "{good}");
        }
        for bad in ["+", "-", "l r", "LR", "l\"r", "lr\r\n"] {
            assert!(rights(bad).is_err(), "{bad:?}");
        }
    }
}
