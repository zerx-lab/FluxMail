//! Runs the local rules and the automatic reply on mail that arrived (see
//! [`super`]).
//!
//! The drivers note the unread mail that lands in an inbox of an account
//! the engine runs the rules for ([`super::note_arrivals`]); the account's
//! worker calls [`run`] when its round is over. The rules therefore run
//! only while the app runs, and mail that arrived while it was closed is
//! never filtered afterwards. The mail is announced as new before the rules
//! see it: one a rule files elsewhere or deletes shows up in the inbox
//! first.
//!
//! The rules run in order for each message, and what the matching ones ask
//! happens together: flags and keywords first, then the copies, then the
//! move (`Delete` is a move to the trash). A second `MoveTo` files a copy,
//! as a second Sieve `fileinto` does. A rule with `stop` ends the rules for
//! the message. A condition about what the account has not stored of the
//! message (a header field or the body, when the whole message cannot be
//! read) does not hold, whether or not it is negated.
//!
//! The automatic reply answers first, whatever the rules do with the
//! message, to the envelope sender, once per sender and [`Vacation::days`]
//! (one by default), and never where RFC 3834 and RFC 5230 say not to: mail
//! that is no personal message (`Auto-Submitted` but `no`, `List-*`, a bulk,
//! list or junk `Precedence`), mail from a bounce, a system or a list
//! address, mail without a `Return-Path` or with a null one, mail from an
//! own address, and mail that was not addressed to one of the account's
//! identities.

use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::sync::Arc;

use fluxmail_proto::{
    AccountId, ComposeId, Correspondent, DraftHeader, EmailAddress, FlagChange, Identity,
    MailboxId, MailboxRole, MatchKind, MessageId, MessageSummary, OutboxKind, Rule, RuleAction,
    RuleCondition, TextMatch, Vacation,
};

use crate::compose::{self, Outgoing, Reply};
use crate::engine::flags::change_flags;
use crate::engine::moves::{copy_with, ensure_settled, move_after_copies};
use crate::engine::outgoing::{enqueue, ensure_identity};
use crate::engine::place::place;
use crate::engine::rules::script::DEFAULT_DAYS;
use crate::engine::rules::{Host, host};
use crate::parse;
use crate::parse::arrival::{self, Arrival, ReturnPath};
use crate::shared::{Ctx, Locked, Shared, Signals};
use crate::storage::MessageLocation;
use crate::{Envelope, Error, NewOutbox, OutboxPhase};

/// Reads the whole message `id`, which is at `location`, from where it is
/// kept: this device, else the server.
pub(crate) type Source<'a> = dyn FnMut(MessageId, MessageLocation) -> Result<Vec<u8>, Error> + 'a;

/// What the rules need to know about the account, read once per batch.
struct Plan {
    /// The rules that are on.
    rules: Vec<Rule>,
    /// The automatic reply, when it is on and today is within its dates.
    vacation: Option<Vacation>,
    identities: Vec<Identity>,
    inboxes: BTreeSet<MailboxId>,
    trash: Option<MailboxId>,
}

impl Plan {
    /// `None` when there is nothing to run: the engine does not run the
    /// account's rules, or they are all off.
    fn of(storage: &mut Locked<'_>, account: AccountId, now: i64) -> Result<Option<Self>, Error> {
        let Some(stored) = storage.account(account)? else {
            return Ok(None);
        };
        if stored.settings.as_ref().map(host) != Some(Host::Local) {
            return Ok(None);
        }
        let kept = storage.local_rules(account)?;
        let rules: Vec<Rule> = kept.rules.into_iter().filter(|rule| rule.enabled).collect();
        let vacation = Some(kept.vacation).filter(|vacation| {
            vacation.enabled
                && vacation.from.is_none_or(|from| now >= from)
                && vacation.until.is_none_or(|until| now < until)
        });
        if rules.is_empty() && vacation.is_none() {
            return Ok(None);
        }
        ensure_identity(storage, &stored)?;
        let mailboxes = storage.mailboxes(Some(account))?;
        let inboxes = mailboxes
            .iter()
            .filter(|row| row.mailbox.role == MailboxRole::Inbox)
            .map(|row| row.mailbox.id)
            .collect();
        let trash = mailboxes
            .iter()
            .find(|row| row.mailbox.role == MailboxRole::Trash && row.mailbox.selectable)
            .map(|row| row.mailbox.id);
        Ok(Some(Self {
            rules,
            vacation,
            identities: storage.identities(Some(account))?,
            inboxes,
            trash,
        }))
    }

    /// Whether a message's whole text is needed: for the reply's checks, for
    /// a condition that reads it, or to forward it.
    fn needs_source(&self) -> bool {
        self.vacation.is_some()
            || self.rules.iter().any(|rule| {
                rule.conditions.iter().any(|condition| {
                    matches!(
                        condition,
                        RuleCondition::Body(_) | RuleCondition::Header { .. }
                    )
                }) || rule
                    .actions
                    .iter()
                    .any(|action| matches!(action, RuleAction::Forward(_)))
            })
    }

    fn identity(&self, address: &str) -> Option<&Identity> {
        self.identities
            .iter()
            .find(|identity| identity.address.as_str().eq_ignore_ascii_case(address))
    }
}

/// A message the rules look at, with what is known of it.
struct Facts<'a> {
    summary: &'a MessageSummary,
    /// The whole message, when it could be read.
    raw: Option<&'a [u8]>,
    header: Option<&'a Arrival>,
    text: OnceCell<Option<String>>,
}

impl Facts<'_> {
    /// The text of the body: that of the whole message, else the start of
    /// it the account kept.
    fn text(&self) -> Option<&str> {
        self.text
            .get_or_init(|| match self.raw {
                Some(raw) => parse::body(self.summary.id, raw).text,
                None => self.summary.preview.clone(),
            })
            .as_deref()
    }
}

/// What the rules that matched a message ask for.
#[derive(Default)]
struct Outcome {
    flags: FlagChange,
    copies: Vec<MailboxId>,
    /// Where the message goes: the first `MoveTo`.
    home: Option<MailboxId>,
    delete: bool,
    forwards: Vec<EmailAddress>,
}

impl Outcome {
    fn add(&mut self, rule: &Rule) {
        for action in &rule.actions {
            match action {
                RuleAction::MarkRead => self.flags.seen = Some(true),
                RuleAction::Flag => self.flags.flagged = Some(true),
                RuleAction::AddKeyword(keyword) => {
                    if !self.flags.add_keywords.contains(keyword) {
                        self.flags.add_keywords.push(keyword.clone());
                    }
                }
                RuleAction::MoveTo(to) if self.home.is_none() => self.home = Some(*to),
                RuleAction::MoveTo(to) | RuleAction::CopyTo(to) => {
                    if !self.copies.contains(to) {
                        self.copies.push(*to);
                    }
                }
                RuleAction::Delete => self.delete = true,
                RuleAction::Forward(address) => {
                    if !self.forwards.contains(address) {
                        self.forwards.push(address.clone());
                    }
                }
            }
        }
    }
}

/// Runs the account's rules and automatic reply on `arrivals`, the unread
/// mail that arrived in its inbox. A message that cannot be dealt with is
/// logged and the others go on. `source` reads a message the account has
/// not stored whole.
pub(crate) fn run(
    shared: &Arc<Shared>,
    signals: &Signals,
    account: AccountId,
    arrivals: Vec<MessageId>,
    source: &mut Source<'_>,
) -> Result<(), Error> {
    let ctx = Ctx {
        shared,
        account,
        signals,
    };
    let now = shared.clock.now();
    let (plan, messages) = {
        let mut storage = ctx.lock()?;
        let Some(plan) = Plan::of(&mut storage, account, now)? else {
            return Ok(());
        };
        let messages: Vec<MessageSummary> = storage
            .summaries(&arrivals)?
            .into_iter()
            .filter(|summary| summary.account == account && plan.inboxes.contains(&summary.mailbox))
            .collect();
        (plan, messages)
    };
    let run = Run {
        shared,
        ctx,
        plan,
        now,
    };
    for summary in &messages {
        let raw = if run.plan.needs_source() {
            run.raw_of(summary.id, source)
        } else {
            None
        };
        let header = raw.as_deref().and_then(arrival::read);
        let facts = Facts {
            summary,
            raw: raw.as_deref(),
            header: header.as_ref(),
            text: OnceCell::new(),
        };
        if let Err(error) = run.message(&facts) {
            log::warn!(
                "account {account}: cannot run the rules on message {}: {error}",
                summary.id
            );
        }
    }
    Ok(())
}

struct Run<'a> {
    shared: &'a Arc<Shared>,
    ctx: Ctx<'a>,
    plan: Plan,
    now: i64,
}

impl Run<'_> {
    /// The whole message, when it can be had.
    fn raw_of(&self, id: MessageId, source: &mut Source<'_>) -> Option<Vec<u8>> {
        let found = self
            .ctx
            .lock()
            .and_then(|storage| Ok((storage.message_body(id)?, storage.message_location(id)?)));
        let (body, location) = match found {
            Ok(found) => found,
            Err(error) => {
                log::warn!("cannot look up message {id} to run the rules on it: {error}");
                return None;
            }
        };
        if body.is_some() {
            return body;
        }
        match source(id, location?) {
            Ok(raw) => Some(raw),
            Err(error) => {
                log::warn!(
                    "account {}: cannot read message {id} to run the rules on it: {error}",
                    self.ctx.account
                );
                None
            }
        }
    }

    fn message(&self, facts: &Facts<'_>) -> Result<(), Error> {
        if let (Some(vacation), Some(header)) = (&self.plan.vacation, facts.header)
            && let Some((sender, reply)) = self.answer(vacation, facts.summary, header)?
        {
            enqueue(self.shared, reply)?;
            self.ctx
                .lock()?
                .record_vacation_reply(self.ctx.account, &sender, self.now)?;
        }
        let mut outcome = Outcome::default();
        for rule in &self.plan.rules {
            if holds(rule, facts) {
                outcome.add(rule);
                if rule.stop {
                    break;
                }
            }
        }
        self.file(facts.summary.id, &outcome)?;
        for address in &outcome.forwards {
            match facts.raw {
                Some(raw) => self.forward(facts.summary, raw, address)?,
                None => log::warn!(
                    "account {}: cannot forward message {}: it could not be read",
                    self.ctx.account,
                    facts.summary.id
                ),
            }
        }
        Ok(())
    }

    /// Changes the message's flags, copies it and moves it, as the rules
    /// that matched ask.
    fn file(&self, id: MessageId, outcome: &Outcome) -> Result<(), Error> {
        let push = |account: AccountId| self.shared.push_flags(account);
        let target = if outcome.delete {
            if self.plan.trash.is_none() {
                log::warn!(
                    "account {}: cannot delete message {id}: the account has no trash folder",
                    self.ctx.account
                );
            }
            self.plan.trash
        } else {
            outcome.home
        };
        let mut storage = self.ctx.lock()?;
        if outcome.flags != FlagChange::default() {
            let placed = place(&*storage, vec![id])?;
            change_flags(self.shared, &mut storage, placed, &outcome.flags)?;
        }
        if !outcome.copies.is_empty() {
            // A message that is copied is not to be moved before the
            // server is done with the copy, except by this very run.
            ensure_settled(&*storage, place(&*storage, vec![id])?.iter())?;
        }
        for &to in &outcome.copies {
            let placed = place(&*storage, vec![id])?;
            copy_with(self.shared, &push, &mut storage, placed, to)?;
        }
        if let Some(to) = target {
            let placed = place(&*storage, vec![id])?;
            move_after_copies(
                self.shared,
                &push,
                &mut storage,
                placed,
                to,
                &FlagChange::default(),
            )?;
        }
        Ok(())
    }

    /// Queues `raw` as it is for `address`, sent as the account's default
    /// identity; not to an address of the account's own, which would send
    /// it round in circles.
    fn forward(
        &self,
        summary: &MessageSummary,
        raw: &[u8],
        address: &EmailAddress,
    ) -> Result<(), Error> {
        if self.plan.identity(address.as_str()).is_some() {
            return Ok(());
        }
        let sender = self
            .plan
            .identities
            .iter()
            .find(|identity| identity.is_default)
            .or(self.plan.identities.first())
            .ok_or_else(|| {
                Error::OutgoingInvalid("the account has no identity to forward as".to_owned())
            })?;
        enqueue(
            self.shared,
            NewOutbox {
                compose: ComposeId(0),
                account: self.ctx.account,
                kind: OutboxKind::Send,
                phase: OutboxPhase::Ready,
                raw: raw.to_vec(),
                envelope: Envelope::new(sender.address.as_str(), vec![address.as_str().to_owned()]),
                subject: summary.subject.clone(),
                to: vec![Correspondent {
                    name: None,
                    address: address.as_str().to_owned(),
                }],
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: None,
                queued_at: self.now,
                schedule: None,
            },
        )
    }

    /// The automatic reply to the message, with the address it answers;
    /// `None` when it is not to be answered (see the module's rules).
    fn answer(
        &self,
        vacation: &Vacation,
        summary: &MessageSummary,
        header: &Arrival,
    ) -> Result<Option<(String, NewOutbox)>, Error> {
        let ReturnPath::Address(sender) = &header.return_path else {
            return Ok(None);
        };
        if header.unattended || automatic_sender(sender) || self.plan.identity(sender).is_some() {
            return Ok(None);
        }
        let Some(addressed) = header
            .recipients
            .iter()
            .find_map(|recipient| self.plan.identity(recipient))
        else {
            return Ok(None);
        };
        let from = vacation
            .identity
            .and_then(|id| {
                self.plan
                    .identities
                    .iter()
                    .find(|identity| identity.id == id)
            })
            .unwrap_or(addressed);
        let wait = i64::from(vacation.days.unwrap_or(DEFAULT_DAYS)).saturating_mul(86_400);
        let sent = self
            .ctx
            .lock()?
            .vacation_reply_sent(self.ctx.account, sender)?;
        if sent.is_some_and(|at| self.now < at.saturating_add(wait)) {
            return Ok(None);
        }
        let address = from.address.as_str().to_owned();
        let outgoing = Outgoing {
            from: Correspondent {
                name: (!from.name.is_empty()).then(|| from.name.clone()),
                address: address.clone(),
            },
            reply_to: None,
            to: vec![Correspondent {
                name: None,
                address: sender.clone(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: vacation
                .subject
                .clone()
                .unwrap_or_else(|| format!("Auto: {}", summary.subject)),
            text: Some(vacation.text.clone()),
            html: vacation.html.clone(),
            files: Vec::new(),
            reply: header.message_id.clone().map(|message_id| Reply {
                message_id,
                in_reply_to: header.in_reply_to.clone(),
                references: header.references.clone(),
            }),
            date: self.now,
            message_id: compose::new_message_id(&address),
            request_receipt: false,
            autocrypt: None,
            priority: None,
            sensitivity: None,
            headers: vec![DraftHeader {
                name: "Auto-Submitted".to_owned(),
                value: "auto-replied".to_owned(),
            }],
            calendar: None,
        };
        let reply = NewOutbox {
            compose: ComposeId(0),
            account: self.ctx.account,
            kind: OutboxKind::Send,
            phase: OutboxPhase::Ready,
            raw: compose::build(&outgoing),
            envelope: compose::envelope(&outgoing),
            subject: outgoing.subject.clone(),
            to: outgoing.to.clone(),
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: self.now,
            schedule: None,
        };
        Ok(Some((sender.clone(), reply)))
    }
}

/// Whether the address is one that nobody reads or that carries a list or a
/// system's mail: bounces, postmasters, `no-reply` and list administrivia.
fn automatic_sender(address: &str) -> bool {
    let local = address
        .rsplit_once('@')
        .map_or(address, |(local, _)| local)
        .to_ascii_lowercase();
    matches!(
        local.as_str(),
        "mailer-daemon"
            | "postmaster"
            | "no-reply"
            | "noreply"
            | "donotreply"
            | "do-not-reply"
            | "bounce"
            | "bounces"
    ) || local.ends_with("-request")
        || local.ends_with("-bounces")
        || local.starts_with("owner-")
}

/// Whether the rule applies to the message: all its conditions hold, or any
/// one of them; a rule with none applies to every message.
fn holds(rule: &Rule, facts: &Facts<'_>) -> bool {
    if rule.conditions.is_empty() {
        return true;
    }
    let mut results = rule
        .conditions
        .iter()
        .map(|condition| condition_holds(condition, facts));
    if rule.all {
        results.all(|held| held)
    } else {
        results.any(|held| held)
    }
}

fn condition_holds(condition: &RuleCondition, facts: &Facts<'_>) -> bool {
    let summary = facts.summary;
    match condition {
        RuleCondition::From(wanted) => text_holds(
            wanted,
            summary
                .from
                .iter()
                .flat_map(|who| [Some(who.address.as_str()), who.name.as_deref()])
                .flatten(),
        ),
        RuleCondition::To(wanted) => text_holds(
            wanted,
            summary
                .to
                .iter()
                .chain(&summary.cc)
                .flat_map(|who| [Some(who.address.as_str()), who.name.as_deref()])
                .flatten(),
        ),
        RuleCondition::Subject(wanted) => text_holds(wanted, [summary.subject.as_str()]),
        RuleCondition::Body(wanted) => facts.text().is_some_and(|text| text_holds(wanted, [text])),
        RuleCondition::Header { name, value } => facts
            .header
            .is_some_and(|header| text_holds(value, header.values(name))),
        RuleCondition::LargerThan(size) => u64::from(summary.size) > *size,
        RuleCondition::SmallerThan(size) => u64::from(summary.size) < *size,
        RuleCondition::HasAttachment => summary.has_attachments,
    }
}

/// Whether any of `candidates` matches, ignoring letter case; `negated`
/// turns that around.
fn text_holds<'a>(wanted: &TextMatch, candidates: impl IntoIterator<Item = &'a str>) -> bool {
    let needle = wanted.value.to_lowercase();
    let matched = candidates.into_iter().any(|text| {
        let text = text.to_lowercase();
        match wanted.how {
            MatchKind::Contains => text.contains(&needle),
            MatchKind::Is => text == needle,
        }
    });
    matched != wanted.negated
}

#[cfg(test)]
mod tests;
