//! Rules and the automatic reply for an account whose server has none and
//! that has no ManageSieve server: the engine keeps them in storage (see
//! [`LocalRules`]) and runs them on this device, so nothing runs while the
//! app is closed.

use std::collections::BTreeSet;

use fluxmail_proto::{AccountId, Event, MailboxId, Rule, RuleAction, RuleHost, RuleSet, Vacation};

use super::Engine;
use crate::{Error, LocalRules, Storage, ops};

pub(crate) mod arrival;

impl Engine {
    pub(super) fn local_rule_set(&self, account: AccountId) -> Result<RuleSet, Error> {
        let kept = self.shared.lock()?.local_rules(account)?;
        Ok(rule_set(kept.rules))
    }

    pub(super) fn local_vacation(&self, account: AccountId) -> Result<Vacation, Error> {
        Ok(self.shared.lock()?.local_rules(account)?.vacation)
    }

    /// Keeps `rules` for the account, refusing the lot when one files mail in
    /// a mailbox the account does not have.
    pub(super) fn set_local_rules(
        &self,
        account: AccountId,
        rules: Vec<Rule>,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let folders = filing_folders(&*storage, account)?;
        for rule in &rules {
            check_folders(rule, &folders)?;
        }
        let mut kept = storage.local_rules(account)?;
        kept.rules = rules;
        keep(&mut *storage, account, &kept)?;
        storage.publish(Event::RulesChanged {
            account,
            rules: rule_set(kept.rules),
        });
        Ok(())
    }

    /// Keeps the automatic reply for the account. A changed reply starts
    /// over: every sender who got the earlier one gets this one.
    pub(super) fn set_local_vacation(
        &self,
        account: AccountId,
        vacation: Vacation,
    ) -> Result<(), Error> {
        if vacation.days == Some(0) {
            return Err(Error::InvalidRule(
                "an automatic reply waits at least one day before it answers a sender again"
                    .to_owned(),
            ));
        }
        if let (Some(from), Some(until)) = (vacation.from, vacation.until)
            && until <= from
        {
            return Err(Error::InvalidRule(
                "the automatic reply ends before it starts".to_owned(),
            ));
        }
        let mut storage = self.shared.lock()?;
        if let Some(id) = vacation.identity {
            let identity = storage.identity(id)?.ok_or(Error::IdentityNotFound(id))?;
            if identity.account != account {
                return Err(Error::CrossAccount);
            }
        }
        let mut kept = storage.local_rules(account)?;
        let changed = kept.vacation != vacation;
        kept.vacation = vacation;
        keep(&mut *storage, account, &kept)?;
        if changed {
            storage.clear_vacation_replies(account)?;
        }
        storage.publish(Event::VacationChanged {
            account,
            vacation: kept.vacation,
        });
        Ok(())
    }
}

fn keep(storage: &mut dyn Storage, account: AccountId, kept: &LocalRules) -> Result<(), Error> {
    if storage.set_local_rules(account, kept)? {
        Ok(())
    } else {
        Err(Error::AccountNotFound(account))
    }
}

fn rule_set(rules: Vec<Rule>) -> RuleSet {
    RuleSet {
        host: RuleHost::Local,
        rules,
        editable: true,
    }
}

/// The mailboxes of the account that mail can be filed in: those that hold
/// messages, on a server or only here.
fn filing_folders(storage: &dyn Storage, account: AccountId) -> Result<BTreeSet<MailboxId>, Error> {
    Ok(storage
        .mailboxes(Some(account))?
        .into_iter()
        .filter(|stored| stored.mailbox.selectable && !ops::is_placeholder(&stored.remote))
        .map(|stored| stored.mailbox.id)
        .collect())
}

fn check_folders(rule: &Rule, folders: &BTreeSet<MailboxId>) -> Result<(), Error> {
    for action in &rule.actions {
        if let RuleAction::MoveTo(id) | RuleAction::CopyTo(id) = action
            && !folders.contains(id)
        {
            let who = if rule.name.is_empty() {
                "a rule".to_owned()
            } else {
                format!("rule {:?}", rule.name)
            };
            return Err(Error::InvalidRule(format!(
                "{who} files mail in mailbox {id}, which the account does not have or cannot file mail in"
            )));
        }
    }
    Ok(())
}
