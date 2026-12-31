//! Runs the local rules and the automatic reply on mail that arrived (see
//! [`super`]).
//!
//! The drivers note the unread mail that lands in an inbox of an account
//! the engine runs the rules for ([`super::note_arrivals`]); the account's
//! worker calls [`run`] when its round is over. The rules therefore run
//! only while the app runs, and mail that arrived while it was closed is
//! never filtered afterwards. The mail is announced as new before the rules
//! see it when its inbox announces new mail: one a rule files elsewhere or
//! deletes shows up in the inbox first. Mail of an inbox that does not
//! announce is announced after the rules, when a rule files it in a folder
//! that does (see [`crate::engine::notify`]).
//!
//! The rules run in order for each message, and what the matching ones ask
//! happens together: flags and keywords come first, then the copies, then
//! the message is queued to be forwarded, and the move is last (`Delete` is
//! a move to the trash). A second `MoveTo` files a copy, as a second Sieve
//! `fileinto` does, and a folder gets the message once however many rules
//! file it there (RFC 5228 section 2.10.3). `Discard` and `Redirect` end the
//! message's life here and on the server unless a rule files it somewhere.
//!
//! The message leaves the inbox only when everything else worked: once every
//! forward is sent (see [`crate::Filing`]), and after its copies in the
//! server's queue, which takes the move back when it refuses one. When a
//! folder is gone, the message cannot be read or queued, or a forward is
//! refused or given up, it stays, and the person hears of it. It stays too,
//! and other folders get copies, when a rule files it in the very folder it
//! is in, and when it is redirected to the account itself.
//!
//! A rule with `stop` ends the rules for the message. A condition about what
//! the account has not stored of the message (a header field or the body,
//! when the whole message cannot be read) does not hold, whether or not it
//! is negated; only the preview still tells that a body contains a text.
//!
//! What a condition reads: the envelope sender is the `Return-Path` the
//! receiving server wrote, the envelope recipient its `Delivered-To` and
//! `X-Original-To`; spam scores and virus verdicts are those of the filters
//! in front of the account (see [`Arrival::spam_score`] and
//! [`Arrival::virus`]), and a message nobody scanned has none. `Duplicate`
//! asks storage whether a message with the same `Message-ID` (or the named
//! header) came in within its seconds, and notes this one, whether or not
//! the rules ever got to the condition.
//!
//! The automatic reply answers first, whatever the rules do with the
//! message, to the envelope sender, once per sender and [`Vacation::days`]
//! (one by default) or [`Vacation::seconds`], and never where RFC 3834 and
//! RFC 5230 say not to: mail that is no personal message (`Auto-Submitted`
//! but `no`, `List-*`, a bulk, list or junk `Precedence`), mail from a
//! bounce, a system or a list address, mail without a `Return-Path` or with
//! a null one, mail from an own address, and mail that was not addressed to
//! one of the account's identities.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, PoisonError};

use fluxmail_proto::{
    AccountId, ComposeId, Correspondent, DraftHeader, EmailAddress, FlagChange, Identity,
    MailboxId, MailboxRole, MatchKind, MessageBody, MessageId, MessageSummary, OutboxId,
    OutboxKind, Rule, RuleAction, RuleCondition, Vacation,
};

use super::matching::Matchers;
use crate::compose::{self, Outgoing, Reply};
use crate::engine::flags::change_flags;
use crate::engine::moves::{carry_out, copy_with, ensure_settled, target_account};
use crate::engine::notify;
use crate::engine::outgoing::{enqueue, enqueue_entry, ensure_identity};
use crate::engine::place::place;
use crate::engine::rules::script::DEFAULT_DAYS;
use crate::engine::rules::{Host, host, vacation_host};
use crate::parse;
use crate::parse::arrival::{self, Arrival, ReturnPath};
use crate::shared::{Ctx, Locked, Shared, Signals};
use crate::storage::MessageLocation;
use crate::{Envelope, Error, Filing, NewOutbox, OutboxPhase, StoreFeatures};

/// How long, in seconds, a `Duplicate` condition remembers a message when it
/// names no time: seven days (RFC 7352 section 3).
const DUPLICATE_SECONDS: u32 = 604_800;

/// Reads the whole message `id`, which is at `location`, from where it is
/// kept: this device, else the server.
pub(crate) type Source<'a> = dyn FnMut(MessageId, MessageLocation) -> Result<Vec<u8>, Error> + 'a;

/// What the rules need to know about the account, read once per batch.
struct Plan {
    /// The rules that are on.
    rules: Vec<Rule>,
    /// The regular expressions of the rules, compiled.
    matchers: Matchers,
    /// The headers the `Duplicate` conditions identify messages by, in
    /// lower case; `None` is the `Message-ID`.
    duplicate_headers: BTreeSet<Option<String>>,
    /// The automatic reply, when it is on and today is within its dates.
    vacation: Option<Vacation>,
    identities: Vec<Identity>,
    inboxes: BTreeSet<MailboxId>,
    trash: Option<MailboxId>,
}

impl Plan {
    /// `None` when there is nothing to run: the engine does not run the
    /// account's rules or reply (`features`: what its store server offers,
    /// if it is one), or they are all off.
    fn of(
        storage: &mut Locked<'_>,
        account: AccountId,
        now: i64,
        features: Option<StoreFeatures>,
    ) -> Result<Option<Self>, Error> {
        let Some(stored) = storage.account(account)? else {
            return Ok(None);
        };
        let Some(settings) = stored.settings.as_ref() else {
            return Ok(None);
        };
        let kept = storage.local_rules(account)?;
        let rules: Vec<Rule> = if host(settings, features) == Host::Local {
            kept.rules.into_iter().filter(|rule| rule.enabled).collect()
        } else {
            Vec::new()
        };
        let vacation = Some(kept.vacation).filter(|vacation| {
            vacation_host(settings, features) == Host::Local
                && vacation.enabled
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
        let duplicate_headers = rules
            .iter()
            .flat_map(|rule| &rule.conditions)
            .filter_map(|condition| match condition {
                RuleCondition::Duplicate { header, .. } => {
                    Some(header.as_ref().map(|name| name.to_ascii_lowercase()))
                }
                _ => None,
            })
            .collect();
        Ok(Some(Self {
            matchers: Matchers::of(&rules),
            duplicate_headers,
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
                        RuleCondition::Body(_)
                            | RuleCondition::Header { .. }
                            | RuleCondition::EnvelopeFrom(_)
                            | RuleCondition::EnvelopeTo(_)
                            | RuleCondition::SpamScore { .. }
                            | RuleCondition::Virus { .. }
                            | RuleCondition::Duplicate { .. }
                    )
                }) || rule.actions.iter().any(|action| {
                    matches!(
                        action,
                        RuleAction::Forward(_)
                            | RuleAction::Redirect(_)
                            | RuleAction::ForwardAsAttachment(_)
                    )
                })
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
    body: OnceCell<MessageBody>,
    now: i64,
    /// When each id a `Duplicate` condition looks for was last seen.
    seen: &'a BTreeMap<String, i64>,
    matchers: &'a Matchers,
}

impl Facts<'_> {
    fn body(&self) -> Option<&MessageBody> {
        self.raw
            .map(|raw| self.body.get_or_init(|| parse::body(self.summary.id, raw)))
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
    /// The message is dropped for good unless it goes somewhere.
    discard: bool,
    forwards: Vec<EmailAddress>,
    /// Those of `forwards` that get the message in place of the account: it
    /// is dropped as with `discard` once it is sent to all of them.
    redirects: Vec<EmailAddress>,
    attachments: Vec<EmailAddress>,
    notifications: Vec<(EmailAddress, Option<String>)>,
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
                RuleAction::Discard => self.discard = true,
                RuleAction::Forward(address) => self.forward(address),
                RuleAction::Redirect(address) => {
                    self.forward(address);
                    self.redirects.push(address.clone());
                }
                RuleAction::ForwardAsAttachment(address) => {
                    if !self.attachments.contains(address) {
                        self.attachments.push(address.clone());
                    }
                }
                RuleAction::Notify { to, message } => {
                    if !self.notifications.iter().any(|(sent, _)| sent == to) {
                        self.notifications.push((to.clone(), message.clone()));
                    }
                }
                // Rules with these are refused when they are set (see
                // `super::check_rule`): the engine cannot refuse a
                // message that is in the inbox already or edit one the
                // server keeps.
                RuleAction::Reject(_)
                | RuleAction::Ereject(_)
                | RuleAction::AddHeader { .. }
                | RuleAction::DeleteHeader { .. } => {
                    log::warn!("a local rule asks for something the engine cannot do: {action:?}");
                }
            }
        }
    }

    fn forward(&mut self, address: &EmailAddress) {
        if !self.forwards.contains(address) {
            self.forwards.push(address.clone());
        }
    }
}

/// Runs the account's rules and automatic reply on `arrivals`, the unread
/// mail that arrived in its inbox. A message that cannot be dealt with is
/// logged and the others go on; the first such failure is returned in the
/// end. `source` reads a message the account has not stored whole. While the
/// account is held, what has not been dealt with leaves `arrivals` and is
/// noted in `signals` again, for a later pass.
pub(crate) fn run(
    shared: &Arc<Shared>,
    signals: &Signals,
    account: AccountId,
    arrivals: &mut Vec<MessageId>,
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
        let features = shared.submissions.store_features(account);
        let Some(plan) = Plan::of(&mut storage, account, now, features)? else {
            return Ok(());
        };
        let messages: Vec<MessageSummary> = storage
            .summaries(arrivals)?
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
    let needs_source = run.plan.needs_source();
    let checks_attachments = run
        .plan
        .rules
        .iter()
        .any(|rule| rule.conditions.contains(&RuleCondition::HasAttachment));
    let mut failure = None;
    let mut ran = messages.len();
    for (done, summary) in messages.iter().enumerate() {
        let raw = if needs_source || (checks_attachments && summary.has_attachments.is_none()) {
            run.raw_of(summary.id, source)
        } else {
            None
        };
        let pass = shared.rules_pass(account);
        let _pass = pass.lock().unwrap_or_else(PoisonError::into_inner);
        // A removal being confirmed has counted this mail where it is. The
        // queue is in memory: quitting with a POP3 account's removal still
        // being asked about leaves what waits here unfiltered.
        if run.ctx.lock()?.downloads_held(account) {
            let waiting: Vec<_> = messages.iter().skip(done).map(|left| left.id).collect();
            arrivals.retain(|id| !waiting.contains(id));
            signals.note_arrivals(&waiting);
            ran = done;
            break;
        }
        if let Err(error) = run.message(summary, raw.as_deref()) {
            log::warn!(
                "account {account}: cannot run the rules on message {}: {error}",
                summary.id
            );
            failure.get_or_insert(error);
        }
    }
    let landed: Vec<_> = messages
        .iter()
        .take(ran)
        .map(|summary| (summary.id, summary.mailbox))
        .collect();
    if let Err(error) = run
        .ctx
        .lock()
        .and_then(|mut storage| notify::announce_filed(&mut storage, account, &landed))
    {
        log::warn!("account {account}: cannot announce the mail its rules filed: {error}");
    }
    failure.map_or(Ok(()), Err)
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

    /// The ids the `Duplicate` conditions identify `header`'s message by.
    fn duplicate_keys(&self, header: Option<&Arrival>) -> Vec<String> {
        let Some(header) = header else {
            return Vec::new();
        };
        self.plan
            .duplicate_headers
            .iter()
            .filter_map(|name| duplicate_key(name.as_deref(), header))
            .collect()
    }

    fn message(&self, summary: &MessageSummary, raw: Option<&[u8]>) -> Result<(), Error> {
        let header = raw.and_then(arrival::read);
        let keys = self.duplicate_keys(header.as_ref());
        let mut seen = BTreeMap::new();
        if !keys.is_empty() {
            let storage = self.ctx.lock()?;
            for key in &keys {
                if let Some(at) = storage.duplicate_seen(self.ctx.account, key)? {
                    seen.insert(key.clone(), at);
                }
            }
        }
        let facts = Facts {
            summary,
            raw,
            header: header.as_ref(),
            body: OnceCell::new(),
            now: self.now,
            seen: &seen,
            matchers: &self.plan.matchers,
        };
        if let (Some(vacation), Some(header)) = (&self.plan.vacation, facts.header)
            && let Some((sender, reply)) = self.answer(vacation, summary, header)?
        {
            enqueue(self.shared, reply)?;
            self.ctx
                .lock()?
                .record_vacation_reply(self.ctx.account, &sender, self.now)?;
        }
        let mut outcome = Outcome::default();
        for rule in &self.plan.rules {
            if holds(rule, &facts) {
                outcome.add(rule);
                if rule.stop {
                    break;
                }
            }
        }
        if !keys.is_empty() {
            let mut storage = self.ctx.lock()?;
            for key in &keys {
                storage.record_duplicate(self.ctx.account, key, self.now)?;
            }
        }
        // What fails keeps the message where it is, and nothing else from
        // happening.
        let mut failure = None;
        let (copies, filing) = self.destination(summary, &outcome);
        if let Err(error) = self.copy(summary.id, &outcome.flags, &copies, filing) {
            failure.get_or_insert(error);
        }
        // No forward to an address of its own: it would go in circles.
        let others = |address: &&EmailAddress| self.plan.identity(address.as_str()).is_none();
        let mut forwards = Vec::new();
        for address in outcome.forwards.iter().filter(others) {
            match self.forward(raw, |raw| self.forwarded(summary, raw, address)) {
                Ok(id) => forwards.push(id),
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        for address in outcome.attachments.iter().filter(others) {
            match self.forward(raw, |raw| self.attached(summary, raw, address)) {
                Ok(id) => forwards.push(id),
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        if let Some(filing) = filing
            && failure.is_none()
            && let Err(error) = self.leave(filing, forwards)
        {
            failure = Some(error);
        }
        for (address, text) in &outcome.notifications {
            if let Err(error) = self.notify(summary, address, text.as_deref()) {
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// Has the message leave its folder: at once, or when the last of
    /// `forwards` is sent.
    fn leave(&self, filing: Filing, forwards: Vec<OutboxId>) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        if forwards.is_empty() {
            let push = |account: AccountId| self.shared.push_flags(account);
            return carry_out(self.shared, &push, &mut storage, filing);
        }
        for id in forwards {
            storage.set_outbox_filing(id, Some(filing))?;
        }
        Ok(())
    }

    /// The folders the rules want a copy of the message in, and what becomes
    /// of the message itself when it is not to stay.
    fn destination(
        &self,
        summary: &MessageSummary,
        outcome: &Outcome,
    ) -> (Vec<MailboxId>, Option<Filing>) {
        let id = summary.id;
        let from = summary.mailbox;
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
        // The move brings the message to its target: a copy there as well
        // would be a second one.
        let mut copies: Vec<MailboxId> = outcome
            .copies
            .iter()
            .copied()
            .filter(|to| Some(*to) != target)
            .collect();
        if target == Some(from) || copies.contains(&from) {
            // Filed where it is already: it stays, and is copied elsewhere.
            copies.retain(|to| *to != from);
            if !outcome.delete {
                copies.extend(target.filter(|to| *to != from));
            }
            return (copies, None);
        }
        let filing = |to| {
            Some(Filing {
                message: id,
                from,
                to,
            })
        };
        let dropped = outcome.discard
            || (!outcome.redirects.is_empty()
                && outcome
                    .redirects
                    .iter()
                    .all(|address| self.plan.identity(address.as_str()).is_none()));
        match target {
            Some(to) => (copies, filing(Some(to))),
            None if dropped => {
                // Copied and dropped is moved. To copy it and then delete it
                // would lose the message where a copy is the same object on
                // the server, and wherever the server refuses the copy.
                let last = copies.pop();
                (copies, filing(last))
            }
            None => (copies, None),
        }
    }

    /// Changes the message's flags and copies it to each of `copies`. Fails
    /// when it is not in all of them then, or cannot leave its folder as
    /// `filing` has it.
    fn copy(
        &self,
        id: MessageId,
        flags: &FlagChange,
        copies: &[MailboxId],
        filing: Option<Filing>,
    ) -> Result<(), Error> {
        let push = |account: AccountId| self.shared.push_flags(account);
        let mut storage = self.ctx.lock()?;
        if *flags != FlagChange::default() {
            let placed = place(&*storage, vec![id])?;
            change_flags(self.shared, &mut storage, placed, flags)?;
        }
        if copies.is_empty() && filing.is_none() {
            return Ok(());
        }
        // A message that is copied is not to be moved before the server is
        // done with the copy, except by this very run.
        ensure_settled(&*storage, place(&*storage, vec![id])?.iter())?;
        let mut failure = None;
        if let Some(to) = filing.and_then(|filing| filing.to)
            && let Err(error) = target_account(&*storage, to)
        {
            failure = Some(error);
        }
        for &to in copies {
            let placed = place(&*storage, vec![id])?;
            if let Err(error) = copy_with(self.shared, &push, &mut storage, placed, to) {
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// Queues what `outgoing` makes of the message.
    fn forward(
        &self,
        raw: Option<&[u8]>,
        outgoing: impl FnOnce(&[u8]) -> Result<NewOutbox, Error>,
    ) -> Result<OutboxId, Error> {
        let raw = raw.ok_or_else(|| {
            Error::OutgoingInvalid("the message to forward could not be read".to_owned())
        })?;
        enqueue_entry(self.shared, outgoing(raw)?)
    }

    /// `raw` as it is for `address`, sent as the account's default identity.
    fn forwarded(
        &self,
        summary: &MessageSummary,
        raw: &[u8],
        address: &EmailAddress,
    ) -> Result<NewOutbox, Error> {
        let sender = self.default_identity()?;
        Ok(NewOutbox {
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
        })
    }

    /// A message to `address` that carries `raw` as an attachment, sent as
    /// the account's default identity.
    fn attached(
        &self,
        summary: &MessageSummary,
        raw: &[u8],
        address: &EmailAddress,
    ) -> Result<NewOutbox, Error> {
        let from = self.default_identity()?;
        let raw = compose::without_blind(raw);
        let mut outgoing = self.outgoing(
            from,
            address.as_str(),
            format!("Fwd: {}", summary.subject),
            "The forwarded message is attached.".to_owned(),
            None,
            "auto-generated",
        );
        outgoing.files.push(compose::File {
            name: "forwarded.eml".to_owned(),
            mime_type: "message/rfc822".to_owned(),
            content_id: None,
            data: &raw,
        });
        Ok(self.outbox(&outgoing))
    }

    /// Queues a short message of its own that tells `address` the message
    /// arrived (Sieve `notify`, RFC 5435), sent as the account's default
    /// identity; not to an address of the account's own.
    fn notify(
        &self,
        summary: &MessageSummary,
        address: &EmailAddress,
        text: Option<&str>,
    ) -> Result<(), Error> {
        if self.plan.identity(address.as_str()).is_some() {
            return Ok(());
        }
        let from = self.default_identity()?;
        let sender = summary
            .from
            .as_ref()
            .map_or("somebody", |who| who.address.as_str());
        let text = match text {
            Some(text) => text.to_owned(),
            None => format!("New mail from {sender}: {}", summary.subject),
        };
        let outgoing = self.outgoing(
            from,
            address.as_str(),
            format!("Notification: {}", summary.subject),
            text,
            None,
            "auto-notified",
        );
        enqueue(self.shared, self.outbox(&outgoing))
    }

    fn default_identity(&self) -> Result<&Identity, Error> {
        self.plan
            .identities
            .iter()
            .find(|identity| identity.is_default)
            .or(self.plan.identities.first())
            .ok_or_else(|| {
                Error::OutgoingInvalid("the account has no identity to send as".to_owned())
            })
    }

    /// A message from `from` to `to` that nobody wrote: an automatic reply
    /// or a notification, which `auto_submitted` says (RFC 3834).
    fn outgoing(
        &self,
        from: &Identity,
        to: &str,
        subject: String,
        text: String,
        html: Option<String>,
        auto_submitted: &str,
    ) -> Outgoing<'_> {
        let address = from.address.as_str().to_owned();
        Outgoing {
            from: Correspondent {
                name: (!from.name.is_empty()).then(|| from.name.clone()),
                address: address.clone(),
            },
            reply_to: None,
            to: vec![Correspondent {
                name: None,
                address: to.to_owned(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject,
            text: Some(text),
            html,
            files: Vec::new(),
            reply: None,
            date: self.now,
            message_id: compose::new_message_id(&address),
            request_receipt: false,
            autocrypt: None,
            priority: None,
            sensitivity: None,
            headers: vec![DraftHeader {
                name: "Auto-Submitted".to_owned(),
                value: auto_submitted.to_owned(),
            }],
            calendar: None,
        }
    }

    /// `outgoing`, ready to send.
    fn outbox(&self, outgoing: &Outgoing) -> NewOutbox {
        NewOutbox {
            compose: ComposeId(0),
            account: self.ctx.account,
            kind: OutboxKind::Send,
            phase: OutboxPhase::Ready,
            raw: compose::build(outgoing),
            envelope: compose::envelope(outgoing),
            subject: outgoing.subject.clone(),
            to: outgoing.to.clone(),
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: self.now,
            schedule: None,
        }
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
        let wait = match vacation.seconds {
            Some(seconds) => i64::from(seconds),
            None => i64::from(vacation.days.unwrap_or(DEFAULT_DAYS)).saturating_mul(86_400),
        };
        let sent = self
            .ctx
            .lock()?
            .vacation_reply_sent(self.ctx.account, sender)?;
        if sent.is_some_and(|at| self.now < at.saturating_add(wait)) {
            return Ok(None);
        }
        let mut outgoing = self.outgoing(
            from,
            sender,
            vacation
                .subject
                .clone()
                .unwrap_or_else(|| format!("Auto: {}", summary.subject)),
            vacation.text.clone(),
            vacation.html.clone(),
            "auto-replied",
        );
        outgoing.reply = header.message_id.clone().map(|message_id| Reply {
            message_id,
            in_reply_to: header.in_reply_to.clone(),
            references: header.references.clone(),
        });
        Ok(Some((sender.clone(), self.outbox(&outgoing))))
    }
}

/// What a `Duplicate` condition identifies the message by: the first value
/// of the header `name`, else the `Message-ID`; with the name, so that two
/// conditions on different headers do not meet. `None` when the message has
/// no such id.
fn duplicate_key(name: Option<&str>, header: &Arrival) -> Option<String> {
    match name {
        None => header
            .message_id
            .as_ref()
            .map(|id| format!("message-id:{id}")),
        Some(name) => header
            .values(name)
            .next()
            .map(|value| format!("{name}:{}", value.trim())),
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
    let matchers = facts.matchers;
    match condition {
        RuleCondition::From(wanted) => matchers.holds(
            wanted,
            summary
                .from
                .iter()
                .flat_map(|who| [Some(who.address.as_str()), who.name.as_deref()])
                .flatten(),
        ),
        RuleCondition::To(wanted) => matchers.holds(
            wanted,
            summary
                .to
                .iter()
                .chain(&summary.cc)
                .flat_map(|who| [Some(who.address.as_str()), who.name.as_deref()])
                .flatten(),
        ),
        RuleCondition::Subject(wanted) => matchers.holds(wanted, [summary.subject.as_str()]),
        RuleCondition::Body(wanted) => match facts.body() {
            Some(body) => body
                .text
                .as_deref()
                .is_some_and(|text| matchers.holds(wanted, [text])),
            // The preview is only the start of the text: it can show that
            // the text contains something, not that it lacks it or how it
            // reads as a whole.
            None => {
                wanted.how == MatchKind::Contains
                    && !wanted.negated
                    && summary
                        .preview
                        .as_deref()
                        .is_some_and(|text| matchers.holds(wanted, [text]))
            }
        },
        RuleCondition::Header { name, value } => facts
            .header
            .is_some_and(|header| matchers.holds(value, header.values(name))),
        RuleCondition::LargerThan(size) => u64::from(summary.size) > *size,
        RuleCondition::SmallerThan(size) => u64::from(summary.size) < *size,
        RuleCondition::HasAttachment => summary.has_attachments.unwrap_or_else(|| {
            facts
                .body()
                .is_some_and(|body| parse::has_files(&body.attachments))
        }),
        RuleCondition::EnvelopeFrom(wanted) => facts
            .header
            .and_then(|header| match &header.return_path {
                ReturnPath::Address(address) => Some(address.as_str()),
                ReturnPath::Null => Some(""),
                ReturnPath::Missing => None,
            })
            .is_some_and(|sender| matchers.holds(wanted, [sender])),
        RuleCondition::EnvelopeTo(wanted) => facts.header.is_some_and(|header| {
            let mut recipients = header.envelope_recipients().peekable();
            recipients.peek().is_some() && matchers.holds(wanted, recipients)
        }),
        RuleCondition::SpamScore { at_least, negated } => facts
            .header
            .and_then(Arrival::spam_score)
            .is_some_and(|score| (score >= *at_least) != *negated),
        RuleCondition::Virus { negated } => facts
            .header
            .and_then(Arrival::virus)
            .is_some_and(|found| found != *negated),
        RuleCondition::Duplicate {
            header,
            seconds,
            negated,
        } => facts.header.is_some_and(|arrival| {
            let within = i64::from(seconds.unwrap_or(DUPLICATE_SECONDS));
            let name = header.as_deref().map(str::to_ascii_lowercase);
            let seen = duplicate_key(name.as_deref(), arrival)
                .and_then(|key| facts.seen.get(&key).copied());
            seen.is_some_and(|at| facts.now < at.saturating_add(within)) != *negated
        }),
    }
}

#[cfg(test)]
mod tests;
