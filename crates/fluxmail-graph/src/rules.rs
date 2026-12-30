//! Outlook inbox rules (`mailFolders/inbox/messageRules`, which needs the
//! `MailboxSettings.ReadWrite` scope) as FluxMail's rules.
//!
//! A `messageRule` is a name, an on/off switch, a `sequence` (the order in
//! which Outlook runs rules), `conditions` that must all hold, `exceptions`
//! (the rule is skipped when any one holds) and `actions`. Rules live in the
//! Inbox alone. A rule Graph cannot take is refused as
//! [`RemoteErrorKind::Unsupported`](fluxmail_engine::RemoteErrorKind) before
//! anything changes.
//!
//! - **Name and order.** Outlook needs a name, so a rule without one is
//!   refused. A rule's `sequence` is its place in the list, counted over the
//!   numbers the rules FluxMail cannot model leave free, so no two rules
//!   share one. Rules come back ordered by `sequence`.
//! - **Conditions.** `From` and `To` with `Contains` fill `senderContains`
//!   and `recipientContains` (the `To` and `Cc` addresses); with `Is` they
//!   fill `fromAddresses` and `sentToAddresses`, which take a full address
//!   and nothing else. `Subject` and `Body` with `Contains` fill
//!   `subjectContains` and `bodyContains`; Outlook matches words, never a
//!   whole subject or body, so `Is` is refused there. `HasAttachment` is
//!   `hasAttachments`. `LargerThan` and `SmallerThan` fill `withinSizeRange`,
//!   which counts whole kilobytes (1024 bytes): a larger-than size is
//!   rounded up and a smaller-than size down, so the rule never reaches a
//!   message the size asked it to leave, and a size reads back as a
//!   multiple of 1024. `SmallerThan` under 1 KB is refused. `Header` is
//!   refused: `headerContains` looks for its words anywhere in the headers,
//!   not in the one header the condition names. `Matches` and `Regex`
//!   matches, the envelope, spam score, virus and duplicate conditions are
//!   refused: no predicate of an Outlook rule says them.
//! - **All or any.** Outlook's conditions all have to hold, and the several
//!   words of one condition (`senderContains: ["a", "b"]`) mean any of
//!   them. So two conditions of one kind (two `From` with `Contains`) cannot
//!   both be required, and "any of" is expressible only as several
//!   conditions of one kind, which read back as `all: false`. A rule whose
//!   `all` is `false` over one condition reads back as `all: true`.
//! - **Negation.** A negated text condition goes into `exceptions`, which
//!   skip the rule when any of them holds: the rule applies when none of the
//!   negated conditions holds, which is what several negated conditions
//!   together mean. A negated condition cannot be mixed into an "any of".
//! - **Actions.** `MoveTo` is `moveToFolder` and `CopyTo` is `copyToFolder`
//!   (a folder id; one of each), `MarkRead` is `markAsRead`, `AddKeyword`
//!   is `assignCategories`, `Delete` is `delete` (to Deleted Items; with
//!   `MoveTo` it contradicts and is refused), `Discard` is `permanentDelete`
//!   (no trace in Deleted Items; with any other way of filing the message
//!   it contradicts and is refused), `Forward` is `forwardTo`,
//!   `ForwardAsAttachment` is `forwardAsAttachmentTo`, `Redirect` is
//!   `redirectTo` and `stop` is `stopProcessingRules`. `Flag` is refused: no
//!   action of an Outlook rule flags a message (`markImportance` sets the
//!   importance, not the flag), and so are `Reject`, `Ereject`, `AddHeader`,
//!   `DeleteHeader` and `Notify`, which Outlook rules have no action for.
//!   Outlook runs the actions in its own order, so they read back as: mark
//!   read, categories, copy, move, delete, discard, forward, forward as
//!   attachment, redirect.
//! - **Updates.** A rule whose id the server knows is changed by a `PATCH`,
//!   which replaces each of `conditions`, `exceptions` and `actions` it
//!   names as a whole, so it names only the properties that change; a rule
//!   that is unchanged costs no request. A rule that runs and does what it
//!   did keeps its conditions and actions as the server words them, also
//!   ones that could not be written anew (a move together with a deletion).
//!   An id the server does not know, or none, creates a rule; a rule the
//!   list leaves out is deleted last. A failure on the way undoes, as far as
//!   Graph lets it, the rules created and the ones changed so far. An id the
//!   server lists for a rule that is no longer modelled (changed in Outlook)
//!   fails the whole save before anything is written: written anew, the rule
//!   would lack what made it narrower.
//! - **Not modelled.** Rules that are read-only, or that use a condition or
//!   action FluxMail has no word for (importance, a header or sensitivity
//!   condition, an "any of" across kinds), are left out of [`rules`] and
//!   left alone by [`set_rules`].

use std::collections::HashSet;

use fluxmail_engine::{RemoteError, RemoteErrorKind, ServerRule};
use fluxmail_proto::{EmailAddress, MatchKind, Rule, RuleAction, RuleCondition, TextMatch};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ureq::http::Method;

use crate::http::{Http, Reply, protocol, segment, unsupported};
use crate::wire::Page;

/// Why Outlook cannot say "any of" over what a rule holds.
const ANY_OF: &str = "an Outlook rule runs when all its conditions hold; \"any of\" \
                      is possible only for several conditions of one kind, none negated";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Recipient {
    email_address: Mailbox,
}

/// The address of a `recipient`; its display name is neither sent nor read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Mailbox {
    address: String,
}

impl Recipient {
    fn new(address: &EmailAddress) -> Self {
        Self {
            email_address: Mailbox {
                address: address.as_str().to_owned(),
            },
        }
    }

    /// The address, when it is a valid one.
    fn address(&self) -> Option<EmailAddress> {
        EmailAddress::parse(&self.email_address.address).ok()
    }
}

/// `sizeRange`, in kilobytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SizeRange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    minimum_size: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    maximum_size: Option<i32>,
}

/// The text fields a condition looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    From,
    To,
    Subject,
    Body,
}

/// `messageRulePredicates`, the properties FluxMail uses. A property it
/// does not know makes the whole rule one it cannot model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Predicates {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sender_contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    from_addresses: Vec<Recipient>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recipient_contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sent_to_addresses: Vec<Recipient>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    subject_contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    body_contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    has_attachments: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    within_size_range: Option<SizeRange>,
}

impl Predicates {
    fn has_text(&self, field: Field, whole: bool) -> bool {
        match (field, whole) {
            (Field::From, false) => !self.sender_contains.is_empty(),
            (Field::From, true) => !self.from_addresses.is_empty(),
            (Field::To, false) => !self.recipient_contains.is_empty(),
            (Field::To, true) => !self.sent_to_addresses.is_empty(),
            (Field::Subject, _) => !self.subject_contains.is_empty(),
            (Field::Body, _) => !self.body_contains.is_empty(),
        }
    }

    /// Adds a text condition. `many`: a list may hold several words (the
    /// condition is then "any of them").
    fn add_text(&mut self, field: Field, how: &TextMatch, many: bool) -> Result<(), RemoteError> {
        let value = how.value.trim();
        if value.is_empty() {
            return Err(unsupported("a condition has no text"));
        }
        let whole = match how.how {
            MatchKind::Contains => false,
            MatchKind::Is => true,
            MatchKind::Matches | MatchKind::Regex => {
                return Err(unsupported(
                    "Outlook matches words and whole addresses, not wildcard patterns \
                     or regular expressions",
                ));
            }
        };
        if !many && self.has_text(field, whole) {
            return Err(unsupported(
                "an Outlook rule cannot require two conditions of one kind: \
                 several words in one condition mean any of them",
            ));
        }
        let address = || {
            EmailAddress::parse(value)
                .map(|address| Recipient::new(&address))
                .map_err(|_| {
                    unsupported(
                        "Outlook matches a whole sender or recipient by a full address only",
                    )
                })
        };
        match (field, whole) {
            (Field::From, false) => self.sender_contains.push(value.to_owned()),
            (Field::From, true) => self.from_addresses.push(address()?),
            (Field::To, false) => self.recipient_contains.push(value.to_owned()),
            (Field::To, true) => self.sent_to_addresses.push(address()?),
            (Field::Subject, false) => self.subject_contains.push(value.to_owned()),
            (Field::Body, false) => self.body_contains.push(value.to_owned()),
            (Field::Subject | Field::Body, true) => {
                return Err(unsupported(
                    "Outlook matches words in the subject or the body, not the whole text",
                ));
            }
        }
        Ok(())
    }

    /// The text conditions: field, how, and the values, for the lists that
    /// hold any. `None` when an address is not a valid one.
    fn lists(&self) -> Option<Vec<(Field, MatchKind, Vec<String>)>> {
        fn addresses(list: &[Recipient]) -> Option<Vec<String>> {
            list.iter()
                .map(|recipient| recipient.address().map(|a| a.as_str().to_owned()))
                .collect()
        }
        let all = [
            (
                Field::From,
                MatchKind::Contains,
                self.sender_contains.clone(),
            ),
            (Field::From, MatchKind::Is, addresses(&self.from_addresses)?),
            (
                Field::To,
                MatchKind::Contains,
                self.recipient_contains.clone(),
            ),
            (
                Field::To,
                MatchKind::Is,
                addresses(&self.sent_to_addresses)?,
            ),
            (
                Field::Subject,
                MatchKind::Contains,
                self.subject_contains.clone(),
            ),
            (Field::Body, MatchKind::Contains, self.body_contains.clone()),
        ];
        Some(
            all.into_iter()
                .filter(|(_, _, values)| !values.is_empty())
                .collect(),
        )
    }
}

/// `messageRuleActions`, the properties FluxMail uses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Actions {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    assign_categories: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    copy_to_folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delete: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    forward_as_attachment_to: Vec<Recipient>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    forward_to: Vec<Recipient>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mark_as_read: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    move_to_folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permanent_delete: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    redirect_to: Vec<Recipient>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stop_processing_rules: Option<bool>,
}

/// What a `messageRule` holds that FluxMail writes and compares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Content {
    display_name: String,
    is_enabled: bool,
    sequence: i32,
    #[serde(default)]
    conditions: Predicates,
    #[serde(default)]
    exceptions: Predicates,
    #[serde(default)]
    actions: Actions,
}

// ---- rule to messageRule --------------------------------------------------

/// Builds the conditions and exceptions of one rule.
struct Builder {
    conditions: Predicates,
    exceptions: Predicates,
    /// The rule is "any of": several words of one kind.
    many: bool,
    /// The kind of the first condition of an "any of".
    kind: Option<(Field, MatchKind)>,
}

impl Builder {
    fn text(&mut self, field: Field, how: &TextMatch) -> Result<(), RemoteError> {
        if how.negated {
            if self.many {
                return Err(unsupported(ANY_OF));
            }
            return self.exceptions.add_text(field, how, true);
        }
        if self.many {
            let kind = (field, how.how);
            if self.kind.is_some_and(|first| first != kind) {
                return Err(unsupported(ANY_OF));
            }
            self.kind = Some(kind);
        }
        self.conditions.add_text(field, how, self.many)
    }
}

/// Whole kilobytes as Graph counts them.
fn kilobytes(bytes: u64) -> Result<i32, RemoteError> {
    i32::try_from(bytes).map_err(|_| unsupported("the size is beyond what Outlook counts"))
}

fn content_of(rule: &ServerRule) -> Result<Content, RemoteError> {
    if rule.name.trim().is_empty() {
        return Err(unsupported("an Outlook rule needs a name"));
    }
    // Stopping the rules that follow is an action of its own to Outlook.
    if rule.actions.is_empty() && !rule.stop {
        return Err(unsupported("an Outlook rule needs an action"));
    }
    let mut builder = Builder {
        conditions: Predicates::default(),
        exceptions: Predicates::default(),
        many: !rule.all && rule.conditions.len() > 1,
        kind: None,
    };
    for condition in &rule.conditions {
        match condition {
            RuleCondition::From(how) => builder.text(Field::From, how)?,
            RuleCondition::To(how) => builder.text(Field::To, how)?,
            RuleCondition::Subject(how) => builder.text(Field::Subject, how)?,
            RuleCondition::Body(how) => builder.text(Field::Body, how)?,
            _ if builder.many => return Err(unsupported(ANY_OF)),
            RuleCondition::Header { .. } => {
                return Err(unsupported(
                    "Outlook looks for header words anywhere in the headers, \
                     not in the one header the condition names",
                ));
            }
            RuleCondition::LargerThan(bytes) => {
                let range = builder
                    .conditions
                    .within_size_range
                    .get_or_insert_with(SizeRange::default);
                if range.minimum_size.is_some() {
                    return Err(unsupported("a rule has one lower size limit at most"));
                }
                range.minimum_size = Some(kilobytes(bytes.div_ceil(1024))?);
            }
            RuleCondition::SmallerThan(bytes) => {
                let limit = kilobytes(bytes / 1024)?;
                if limit == 0 {
                    return Err(unsupported(
                        "Outlook counts sizes in whole kilobytes: it cannot say smaller than 1 KB",
                    ));
                }
                let range = builder
                    .conditions
                    .within_size_range
                    .get_or_insert_with(SizeRange::default);
                if range.maximum_size.is_some() {
                    return Err(unsupported("a rule has one upper size limit at most"));
                }
                range.maximum_size = Some(limit);
            }
            RuleCondition::HasAttachment => builder.conditions.has_attachments = Some(true),
            RuleCondition::EnvelopeFrom(_) | RuleCondition::EnvelopeTo(_) => {
                return Err(unsupported(
                    "an Outlook rule cannot test the envelope of a message",
                ));
            }
            RuleCondition::SpamScore { .. } | RuleCondition::Virus { .. } => {
                return Err(unsupported(
                    "an Outlook rule cannot test a message's spam score or virus scan",
                ));
            }
            RuleCondition::Duplicate { .. } => {
                return Err(unsupported(
                    "an Outlook rule cannot tell whether a message was seen before",
                ));
            }
        }
    }
    Ok(Content {
        display_name: rule.name.clone(),
        is_enabled: rule.enabled,
        sequence: 0,
        conditions: builder.conditions,
        exceptions: builder.exceptions,
        actions: actions_to(&rule.actions, rule.stop)?,
    })
}

/// Sets the folder of a move or copy; a second, different one is refused.
fn folder(slot: &mut Option<String>, id: &str) -> Result<(), RemoteError> {
    if id.is_empty() {
        return Err(unsupported("an action names no folder"));
    }
    match slot {
        Some(first) if first != id => Err(unsupported(
            "an Outlook rule moves or copies to one folder at most",
        )),
        _ => {
            *slot = Some(id.to_owned());
            Ok(())
        }
    }
}

/// Adds a recipient to an action's list once.
fn add_recipient(list: &mut Vec<Recipient>, address: &EmailAddress) {
    let recipient = Recipient::new(address);
    if !list.contains(&recipient) {
        list.push(recipient);
    }
}

fn actions_to(actions: &[RuleAction<String>], stop: bool) -> Result<Actions, RemoteError> {
    let mut out = Actions {
        stop_processing_rules: stop.then_some(true),
        ..Actions::default()
    };
    for action in actions {
        match action {
            RuleAction::MoveTo(id) => folder(&mut out.move_to_folder, id)?,
            RuleAction::CopyTo(id) => folder(&mut out.copy_to_folder, id)?,
            RuleAction::MarkRead => out.mark_as_read = Some(true),
            RuleAction::Flag => {
                return Err(unsupported(
                    "no action of an Outlook rule flags a message \
                     (markImportance sets the importance, not the flag)",
                ));
            }
            RuleAction::AddKeyword(name) => {
                let name = name.trim();
                if name.is_empty() {
                    return Err(unsupported("a category needs a name"));
                }
                if !out.assign_categories.iter().any(|known| known == name) {
                    out.assign_categories.push(name.to_owned());
                }
            }
            RuleAction::Delete => out.delete = Some(true),
            RuleAction::Discard => out.permanent_delete = Some(true),
            RuleAction::Forward(address) => add_recipient(&mut out.forward_to, address),
            RuleAction::ForwardAsAttachment(address) => {
                add_recipient(&mut out.forward_as_attachment_to, address);
            }
            RuleAction::Redirect(address) => add_recipient(&mut out.redirect_to, address),
            RuleAction::Reject(_) | RuleAction::Ereject(_) => {
                return Err(unsupported("an Outlook rule cannot refuse a message"));
            }
            RuleAction::AddHeader { .. } | RuleAction::DeleteHeader { .. } => {
                return Err(unsupported(
                    "an Outlook rule cannot add or remove a header of a message",
                ));
            }
            RuleAction::Notify { .. } => {
                return Err(unsupported(
                    "an Outlook rule cannot send a notification of its own",
                ));
            }
        }
    }
    if out.permanent_delete.is_some()
        && (out.delete.is_some() || out.move_to_folder.is_some() || out.copy_to_folder.is_some())
    {
        return Err(unsupported(
            "a rule cannot both delete a message for good and move, copy or delete it",
        ));
    }
    if out.delete.is_some() && out.move_to_folder.is_some() {
        return Err(unsupported(
            "a rule cannot both move a message to a folder and delete it",
        ));
    }
    Ok(out)
}

// ---- messageRule to rule --------------------------------------------------

fn text_condition(field: Field, how: MatchKind, value: String, negated: bool) -> RuleCondition {
    let how = TextMatch {
        how,
        value,
        negated,
    };
    match field {
        Field::From => RuleCondition::From(how),
        Field::To => RuleCondition::To(how),
        Field::Subject => RuleCondition::Subject(how),
        Field::Body => RuleCondition::Body(how),
    }
}

/// The conditions a rule's `conditions` and `exceptions` stand for, and
/// whether all of them must hold; `None` when they are not any FluxMail's
/// model can say.
fn conditions_of(
    conditions: &Predicates,
    exceptions: &Predicates,
) -> Option<(Vec<RuleCondition>, bool)> {
    if exceptions.has_attachments.is_some() || exceptions.within_size_range.is_some() {
        return None;
    }
    let positive = conditions.lists()?;
    let negative = exceptions.lists()?;
    let others = conditions.has_attachments.is_some() || conditions.within_size_range.is_some();
    let any = positive.iter().any(|(_, _, values)| values.len() > 1);
    if any && (positive.len() != 1 || others || !negative.is_empty()) {
        return None;
    }

    let mut out = Vec::new();
    for (field, how, values) in positive {
        out.extend(
            values
                .into_iter()
                .map(|value| text_condition(field, how, value, false)),
        );
    }
    if let Some(range) = &conditions.within_size_range {
        let bytes = |kilobytes: i32| u64::try_from(kilobytes).ok()?.checked_mul(1024);
        if let Some(minimum) = range.minimum_size {
            out.push(RuleCondition::LargerThan(bytes(minimum)?));
        }
        if let Some(maximum) = range.maximum_size {
            out.push(RuleCondition::SmallerThan(bytes(maximum)?));
        }
    }
    match conditions.has_attachments {
        Some(true) => out.push(RuleCondition::HasAttachment),
        Some(false) => return None,
        None => {}
    }
    for (field, how, values) in negative {
        out.extend(
            values
                .into_iter()
                .map(|value| text_condition(field, how, value, true)),
        );
    }
    Some((out, !any))
}

fn actions_of(actions: &Actions) -> Option<Vec<RuleAction<String>>> {
    let mut out = Vec::new();
    if actions.mark_as_read == Some(true) {
        out.push(RuleAction::MarkRead);
    }
    out.extend(
        actions
            .assign_categories
            .iter()
            .map(|name| RuleAction::AddKeyword(name.clone())),
    );
    if let Some(id) = &actions.copy_to_folder {
        out.push(RuleAction::CopyTo(id.clone()));
    }
    if let Some(id) = &actions.move_to_folder {
        out.push(RuleAction::MoveTo(id.clone()));
    }
    if actions.delete == Some(true) {
        out.push(RuleAction::Delete);
    }
    if actions.permanent_delete == Some(true) {
        out.push(RuleAction::Discard);
    }
    for recipient in &actions.forward_to {
        out.push(RuleAction::Forward(recipient.address()?));
    }
    for recipient in &actions.forward_as_attachment_to {
        out.push(RuleAction::ForwardAsAttachment(recipient.address()?));
    }
    for recipient in &actions.redirect_to {
        out.push(RuleAction::Redirect(recipient.address()?));
    }
    Some(out)
}

fn rule_of(id: &str, content: &Content) -> Option<ServerRule> {
    let (conditions, all) = conditions_of(&content.conditions, &content.exceptions)?;
    Some(Rule {
        id: Some(id.to_owned()),
        name: content.display_name.clone(),
        enabled: content.is_enabled,
        all,
        conditions,
        actions: actions_of(&content.actions)?,
        stop: content.actions.stop_processing_rules == Some(true),
    })
}

// ---- the server's rules ---------------------------------------------------

/// A rule as FluxMail's model reads it, with the `messageRule` it came from.
struct Known {
    content: Content,
    rule: ServerRule,
}

/// A rule of the Inbox.
struct Listed {
    id: String,
    /// What Graph says, for the numbers the rules we leave alone hold.
    sequence: i64,
    /// `None` for a rule FluxMail cannot model: read-only, or using what
    /// its model has no word for.
    known: Option<Known>,
}

impl Listed {
    fn of(mut item: Value) -> Result<Self, RemoteError> {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| protocol("Graph listed a rule without an id"))?
            .to_owned();
        let sequence = item.get("sequence").and_then(Value::as_i64).unwrap_or(0);
        let read_only = item.get("isReadOnly").and_then(Value::as_bool) == Some(true);
        // Graph may spell out what is not set (null, or an empty list).
        for part in ["conditions", "exceptions", "actions"] {
            if let Some(Value::Object(properties)) = item.get_mut(part) {
                properties.retain(|_, value| {
                    !(value.is_null() || value.as_array().is_some_and(Vec::is_empty))
                });
            }
        }
        let known = if read_only {
            None
        } else {
            serde_json::from_value::<Content>(item)
                .ok()
                .and_then(|content| {
                    let rule = rule_of(&id, &content)?;
                    Some(Known { content, rule })
                })
        };
        Ok(Self {
            id,
            sequence,
            known,
        })
    }
}

fn collection(http: &Http) -> String {
    http.under("/mailFolders/inbox/messageRules")
}

fn member(http: &Http, id: &str) -> String {
    http.under(&format!("/mailFolders/inbox/messageRules/{}", segment(id)))
}

fn list(http: &Http) -> Result<Vec<Listed>, RemoteError> {
    let mut listed = Vec::new();
    let mut reply = http.get(&collection(http), None)?.ok()?;
    loop {
        let Page { value, next, .. } = reply.json::<Page<Value>>()?;
        for item in value {
            listed.push(Listed::of(item)?);
        }
        match next {
            Some(link) => reply = http.follow(&link, None)?.ok()?,
            None => return Ok(listed),
        }
    }
}

/// The Inbox's rules FluxMail can model, in the order Outlook runs them.
pub(crate) fn rules(http: &Http) -> Result<Vec<ServerRule>, RemoteError> {
    let mut known: Vec<Known> = list(http)?
        .into_iter()
        .filter_map(|listed| listed.known)
        .collect();
    known.sort_by_key(|known| known.content.sequence);
    Ok(known.into_iter().map(|known| known.rule).collect())
}

/// What undoes a step of [`set_rules`].
enum Undo {
    Delete(String),
    /// The body of a `PATCH` that puts the rule back as it was.
    Restore(String, Value),
}

/// Best effort: a failure while undoing leaves what it could not undo.
fn rollback(http: &Http, undo: Vec<Undo>) {
    for step in undo.into_iter().rev() {
        match step {
            Undo::Delete(id) => {
                http.send_empty(Method::DELETE, &member(http, &id)).ok();
            }
            Undo::Restore(id, body) => {
                http.send_json(Method::PATCH, &member(http, &id), &body)
                    .ok();
            }
        }
    }
}

fn body_of(content: &Content) -> Result<Value, RemoteError> {
    serde_json::to_value(content).map_err(|error| protocol(error.to_string()))
}

/// The properties of `new` that differ from `old`: what a `PATCH` names.
fn changes(old: &Content, new: &Content) -> Result<Value, RemoteError> {
    let old = body_of(old)?;
    let mut new = body_of(new)?;
    if let Some(properties) = new.as_object_mut() {
        properties.retain(|name, value| old.get(name) != Some(value));
    }
    Ok(new)
}

/// The `messageRule` to store for `rule`, which the server holds as `known`.
fn wanted_content(known: Option<&Known>, rule: &ServerRule) -> Result<Content, RemoteError> {
    match known {
        // Writing it anew would reword what the person said elsewhere, or
        // fail for what FluxMail only reads.
        Some(Known {
            content,
            rule: held,
        }) if held.conditions == rule.conditions
            && held.all == rule.all
            && held.actions == rule.actions
            && held.stop == rule.stop
            && !rule.name.trim().is_empty() =>
        {
            Ok(Content {
                display_name: rule.name.clone(),
                is_enabled: rule.enabled,
                ..content.clone()
            })
        }
        _ => content_of(rule),
    }
}

/// The rule Graph answers a create or an update with.
fn stored(reply: Reply) -> Result<Listed, RemoteError> {
    Listed::of(reply.json()?)
}

fn read_back(listed: Listed) -> Result<ServerRule, RemoteError> {
    listed
        .known
        .map(|known| known.rule)
        .ok_or_else(|| protocol("Graph stored a rule that does not read back as the one sent"))
}

fn create(http: &Http, content: &Content, undo: &mut Vec<Undo>) -> Result<ServerRule, RemoteError> {
    let reply = http
        .send_json(Method::POST, &collection(http), &body_of(content)?)?
        .ok()?;
    let listed = stored(reply)?;
    undo.push(Undo::Delete(listed.id.clone()));
    read_back(listed)
}

fn update(
    http: &Http,
    id: &str,
    existing: &Known,
    content: &Content,
    undo: &mut Vec<Undo>,
) -> Result<ServerRule, RemoteError> {
    if existing.content == *content {
        return Ok(existing.rule.clone());
    }
    let restore = changes(content, &existing.content)?;
    let patch = changes(&existing.content, content)?;
    let reply = http
        .send_json(Method::PATCH, &member(http, id), &patch)?
        .ok()?;
    undo.push(Undo::Restore(id.to_owned(), restore));
    read_back(stored(reply)?)
}

/// Makes the Inbox's modelled rules the ones in `rules`, in that order; see
/// the module documentation. Returns them as Graph stored them.
pub(crate) fn set_rules(http: &Http, rules: &[ServerRule]) -> Result<Vec<ServerRule>, RemoteError> {
    let mut ids = HashSet::new();
    for id in rules.iter().filter_map(|rule| rule.id.as_deref()) {
        if !ids.insert(id) {
            return Err(protocol("a rule is listed twice"));
        }
    }
    // A new rule Outlook cannot take is refused before any request.
    for rule in rules.iter().filter(|rule| rule.id.is_none()) {
        content_of(rule)?;
    }

    let listed = list(http)?;
    let existing = rules
        .iter()
        .map(|rule| {
            let Some(id) = rule.id.as_deref() else {
                return Ok(None);
            };
            let Some(listed) = listed.iter().find(|listed| listed.id == id) else {
                return Ok(None);
            };
            let known = listed.known.as_ref().ok_or_else(|| {
                RemoteError::new(
                    RemoteErrorKind::InvalidInput,
                    format!(
                        "rule {:?} was changed in Outlook into one FluxMail cannot edit; reload the rules and try again",
                        rule.name
                    ),
                )
            })?;
            Ok(Some((id, known)))
        })
        .collect::<Result<Vec<Option<(&str, &Known)>>, RemoteError>>()?;
    let mut wanted = rules
        .iter()
        .zip(&existing)
        .map(|(rule, existing)| wanted_content(existing.map(|(_, known)| known), rule))
        .collect::<Result<Vec<_>, _>>()?;
    // The rules FluxMail cannot model keep their numbers; the others take
    // the numbers left, in order.
    let held: HashSet<i64> = listed
        .iter()
        .filter(|listed| listed.known.is_none())
        .map(|listed| listed.sequence)
        .collect();
    let mut free = (1..=i32::MAX).filter(|number| !held.contains(&i64::from(*number)));
    for content in &mut wanted {
        content.sequence = free
            .next()
            .ok_or_else(|| protocol("there are no sequence numbers left"))?;
    }

    let mut stored_rules = Vec::with_capacity(rules.len());
    let mut undo = Vec::new();
    for (existing, content) in existing.into_iter().zip(&wanted) {
        let outcome = match existing {
            Some((id, known)) => update(http, id, known, content, &mut undo),
            None => create(http, content, &mut undo),
        };
        match outcome {
            Ok(rule) => stored_rules.push(rule),
            Err(error) => {
                rollback(http, undo);
                return Err(error);
            }
        }
    }

    for listed in &listed {
        if listed.known.is_some() && !ids.contains(listed.id.as_str()) {
            let reply = http.send_empty(Method::DELETE, &member(http, &listed.id))?;
            if reply.status != 404 {
                reply.ok()?;
            }
        }
    }
    Ok(stored_rules)
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::{Credential, Login, RemoteErrorKind, StoreConnector, StoreSession};
    use serde_json::json;

    use super::*;
    use crate::GraphConnector;
    use crate::fake::{FakeGraph, JUNK, TOKEN, TRASH};

    fn open_mailbox(fake: &FakeGraph, address: &str) -> Box<dyn StoreSession> {
        GraphConnector::at(&fake.api())
            .connect(
                "ignored",
                &Login {
                    username: address,
                    credential: Credential::Bearer(TOKEN),
                },
            )
            .unwrap()
    }

    fn open(fake: &FakeGraph) -> Box<dyn StoreSession> {
        open_mailbox(fake, "")
    }

    fn contains(value: &str) -> TextMatch {
        TextMatch {
            how: MatchKind::Contains,
            value: value.to_owned(),
            negated: false,
        }
    }

    fn is(value: &str) -> TextMatch {
        TextMatch {
            how: MatchKind::Is,
            ..contains(value)
        }
    }

    fn not(how: TextMatch) -> TextMatch {
        TextMatch {
            negated: true,
            ..how
        }
    }

    fn address(text: &str) -> EmailAddress {
        EmailAddress::parse(text).unwrap()
    }

    fn rule(conditions: Vec<RuleCondition>, actions: Vec<RuleAction<String>>) -> ServerRule {
        Rule {
            id: None,
            name: "Rule".to_owned(),
            enabled: true,
            all: true,
            conditions,
            actions,
            stop: false,
        }
    }

    fn named(name: &str, rule: ServerRule) -> ServerRule {
        Rule {
            name: name.to_owned(),
            ..rule
        }
    }

    fn recipient(address: &str) -> Value {
        json!({"emailAddress": {"address": address}})
    }

    /// Sets `rule` on a fresh server and returns the rule it stored.
    fn written(rule: ServerRule) -> Value {
        let fake = FakeGraph::start();
        open(&fake).set_rules(&[rule]).unwrap();
        let state = fake.state();
        assert_eq!(state.rules.len(), 1);
        assert!(state.violations.is_empty(), "{:?}", state.violations);
        state.rules[0].clone()
    }

    #[test]
    fn a_rule_is_stored_with_its_name_switch_and_order() {
        let stored = written(Rule {
            enabled: false,
            ..named(
                "From Ada",
                rule(
                    vec![RuleCondition::HasAttachment],
                    vec![RuleAction::MarkRead],
                ),
            )
        });
        assert_eq!(stored["displayName"], "From Ada");
        assert_eq!(stored["isEnabled"], false);
        assert_eq!(stored["sequence"], 1);
        assert_eq!(stored["exceptions"], json!({}));
    }

    #[test]
    fn text_sizes_and_attachments_fill_their_conditions() {
        let stored = written(rule(
            vec![
                RuleCondition::From(contains("ada")),
                RuleCondition::To(contains("me@example.com")),
                RuleCondition::Subject(contains("  invoice  ")),
                RuleCondition::Body(contains("quarterly")),
                RuleCondition::HasAttachment,
                RuleCondition::LargerThan(1500),
                RuleCondition::SmallerThan(5000),
            ],
            vec![RuleAction::MarkRead],
        ));
        assert_eq!(
            stored["conditions"],
            json!({
                "senderContains": ["ada"],
                "recipientContains": ["me@example.com"],
                "subjectContains": ["invoice"],
                "bodyContains": ["quarterly"],
                "hasAttachments": true,
                // Up for a lower limit, down for an upper one.
                "withinSizeRange": {"minimumSize": 2, "maximumSize": 4},
            })
        );
    }

    #[test]
    fn a_whole_address_fills_the_address_conditions_and_reads_back_as_is() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let stored = session
            .set_rules(&[rule(
                vec![
                    RuleCondition::From(is("ada@Example.org")),
                    RuleCondition::To(is("me@example.com")),
                ],
                vec![RuleAction::MarkRead],
            )])
            .unwrap();
        assert_eq!(
            fake.state().rules[0]["conditions"],
            json!({
                "fromAddresses": [recipient("ada@example.org")],
                "sentToAddresses": [recipient("me@example.com")],
            })
        );
        assert_eq!(
            stored[0].conditions,
            vec![
                RuleCondition::From(is("ada@example.org")),
                RuleCondition::To(is("me@example.com")),
            ]
        );
    }

    #[test]
    fn negated_conditions_become_exceptions_that_may_share_a_kind() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let stored = session
            .set_rules(&[rule(
                vec![
                    RuleCondition::From(contains("ada")),
                    RuleCondition::From(not(contains("spam"))),
                    RuleCondition::From(not(contains("bulk"))),
                    RuleCondition::To(not(is("list@example.org"))),
                    RuleCondition::Subject(not(contains("lunch"))),
                    RuleCondition::Body(not(contains("unsubscribe"))),
                ],
                vec![RuleAction::MarkRead],
            )])
            .unwrap();
        let state = fake.state();
        assert_eq!(
            state.rules[0]["conditions"],
            json!({"senderContains": ["ada"]})
        );
        assert_eq!(
            state.rules[0]["exceptions"],
            json!({
                "senderContains": ["spam", "bulk"],
                "sentToAddresses": [recipient("list@example.org")],
                "subjectContains": ["lunch"],
                "bodyContains": ["unsubscribe"],
            })
        );
        assert_eq!(
            stored[0].conditions,
            vec![
                RuleCondition::From(contains("ada")),
                RuleCondition::From(not(contains("spam"))),
                RuleCondition::From(not(contains("bulk"))),
                RuleCondition::To(not(is("list@example.org"))),
                RuleCondition::Subject(not(contains("lunch"))),
                RuleCondition::Body(not(contains("unsubscribe"))),
            ]
        );
        assert!(stored[0].all);
    }

    #[test]
    fn any_of_several_words_of_one_kind_is_one_list_and_reads_back_as_any() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let stored = session
            .set_rules(&[Rule {
                all: false,
                ..rule(
                    vec![
                        RuleCondition::Subject(contains("invoice")),
                        RuleCondition::Subject(contains("receipt")),
                    ],
                    vec![RuleAction::MarkRead],
                )
            }])
            .unwrap();
        assert_eq!(
            fake.state().rules[0]["conditions"],
            json!({"subjectContains": ["invoice", "receipt"]})
        );
        assert!(!stored[0].all);
        assert_eq!(stored[0].conditions.len(), 2);
        assert_eq!(session.rules().unwrap(), stored);

        // One condition is the same whether all or any.
        let one = session
            .set_rules(&[Rule {
                all: false,
                ..rule(
                    vec![RuleCondition::From(contains("ada"))],
                    vec![RuleAction::MarkRead],
                )
            }])
            .unwrap();
        assert!(one[0].all);
    }

    #[test]
    fn each_action_maps_to_its_property_and_reads_back_in_outlooks_order() {
        let stored = written(rule(
            vec![RuleCondition::HasAttachment],
            vec![
                RuleAction::Forward(address("boss@example.com")),
                RuleAction::AddKeyword("Receipts".to_owned()),
                RuleAction::CopyTo(TRASH.to_owned()),
                RuleAction::MoveTo(JUNK.to_owned()),
                RuleAction::AddKeyword("Work".to_owned()),
                RuleAction::AddKeyword(" Work ".to_owned()),
                RuleAction::MarkRead,
            ],
        ));
        assert_eq!(
            stored["actions"],
            json!({
                "markAsRead": true,
                "assignCategories": ["Receipts", "Work"],
                "copyToFolder": TRASH,
                "moveToFolder": JUNK,
                "forwardTo": [recipient("boss@example.com")],
            })
        );

        let stored = written(Rule {
            stop: true,
            ..rule(vec![RuleCondition::HasAttachment], vec![RuleAction::Delete])
        });
        assert_eq!(
            stored["actions"],
            json!({"delete": true, "stopProcessingRules": true})
        );
    }

    #[test]
    fn rules_read_back_as_stored_and_in_sequence_order() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let first = Rule {
            stop: true,
            ..named(
                "First",
                rule(
                    vec![RuleCondition::From(contains("ada"))],
                    vec![
                        RuleAction::Forward(address("boss@example.com")),
                        RuleAction::MoveTo(JUNK.to_owned()),
                    ],
                ),
            )
        };
        let second = Rule {
            enabled: false,
            ..named(
                "Second",
                rule(
                    vec![RuleCondition::LargerThan(10 * 1024)],
                    vec![RuleAction::Delete],
                ),
            )
        };
        let stored = session.set_rules(&[first, second]).unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].name, "First");
        assert!(stored[0].stop && stored[0].enabled);
        assert_eq!(
            stored[0].actions,
            vec![
                RuleAction::MoveTo(JUNK.to_owned()),
                RuleAction::Forward(address("boss@example.com")),
            ]
        );
        assert_eq!(
            stored[1].conditions,
            vec![RuleCondition::LargerThan(10 * 1024)]
        );
        assert!(!stored[1].enabled);
        assert_ne!(stored[0].id, stored[1].id);
        assert_eq!(session.rules().unwrap(), stored);

        // Graph lists rules in no order of its own: `sequence` decides.
        let swapped = vec![stored[1].clone(), stored[0].clone()];
        let again = session.set_rules(&swapped).unwrap();
        assert_eq!(again, swapped);
        assert_eq!(session.rules().unwrap(), swapped);
        let sequences: Vec<i64> = fake
            .state()
            .rules
            .iter()
            .map(|rule| rule["sequence"].as_i64().unwrap())
            .collect();
        assert_eq!(sequences, [2, 1]);
        assert!(fake.state().violations.is_empty());
    }

    #[test]
    fn discard_redirect_and_forward_as_attachment_are_the_outlook_actions_of_the_same_name() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let discarding = named(
            "Discard",
            rule(
                vec![RuleCondition::From(contains("spam"))],
                vec![RuleAction::Discard],
            ),
        );
        let redirecting = named(
            "Redirect",
            rule(
                vec![RuleCondition::From(contains("boss"))],
                vec![
                    RuleAction::MarkRead,
                    RuleAction::Redirect(address("desk@example.com")),
                ],
            ),
        );
        let attaching = named(
            "Attach",
            rule(
                vec![RuleCondition::From(contains("legal"))],
                vec![RuleAction::ForwardAsAttachment(address("law@example.com"))],
            ),
        );
        let stored = session
            .set_rules(&[discarding, redirecting, attaching])
            .unwrap();
        assert_eq!(stored.len(), 3);
        assert_eq!(stored[0].actions, vec![RuleAction::Discard]);
        assert_eq!(
            stored[1].actions,
            vec![
                RuleAction::MarkRead,
                RuleAction::Redirect(address("desk@example.com")),
            ]
        );
        assert_eq!(
            stored[2].actions,
            vec![RuleAction::ForwardAsAttachment(address("law@example.com"))]
        );
        assert_eq!(session.rules().unwrap(), stored);

        let sent = fake.state().rules.clone();
        assert_eq!(sent[0]["actions"], json!({"permanentDelete": true}));
        assert_eq!(
            sent[1]["actions"]["redirectTo"][0]["emailAddress"]["address"],
            "desk@example.com"
        );
        assert_eq!(
            sent[2]["actions"]["forwardAsAttachmentTo"][0]["emailAddress"]["address"],
            "law@example.com"
        );
        assert!(fake.state().violations.is_empty());
    }

    #[test]
    fn rules_that_fluxmail_cannot_model_are_hidden_and_their_numbers_are_kept_free() {
        let fake = FakeGraph::start();
        {
            let mut state = fake.state();
            for (name, sequence, extra) in [
                (
                    "header",
                    1,
                    json!({"conditions": {"headerContains": ["list"]}, "actions": {"markAsRead": true}}),
                ),
                (
                    "importance",
                    2,
                    json!({"conditions": {"importance": "high"}, "actions": {"markAsRead": true}}),
                ),
                (
                    "importance action",
                    3,
                    json!({"conditions": {"senderContains": ["a"]}, "actions": {"markImportance": "high"}}),
                ),
                (
                    "unknown action",
                    4,
                    json!({"conditions": {"senderContains": ["a"]}, "actions": {"pickUpTheMail": true}}),
                ),
                (
                    "read-only",
                    5,
                    json!({"conditions": {"senderContains": ["a"]}, "actions": {"markAsRead": true}, "isReadOnly": true}),
                ),
                (
                    "mixed any",
                    6,
                    json!({"conditions": {"senderContains": ["a", "b"], "subjectContains": ["c"]}, "actions": {"markAsRead": true}}),
                ),
                (
                    "not attachments",
                    7,
                    json!({"conditions": {"hasAttachments": false}, "actions": {"markAsRead": true}}),
                ),
                (
                    "negated size",
                    8,
                    json!({"conditions": {}, "exceptions": {"withinSizeRange": {"minimumSize": 1}}, "actions": {"markAsRead": true}}),
                ),
            ] {
                let mut rule = json!({"displayName": name, "sequence": sequence});
                rule.as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                state.add_rule(rule);
            }
        }
        let mut session = open(&fake);
        assert_eq!(session.rules().unwrap(), Vec::<ServerRule>::new());

        let stored = session
            .set_rules(&[
                rule(
                    vec![RuleCondition::HasAttachment],
                    vec![RuleAction::MarkRead],
                ),
                rule(vec![RuleCondition::HasAttachment], vec![RuleAction::Delete]),
            ])
            .unwrap();
        assert_eq!(stored.len(), 2);
        let state = fake.state();
        let sequences: Vec<i64> = state
            .rules
            .iter()
            .skip(8)
            .map(|rule| rule["sequence"].as_i64().unwrap())
            .collect();
        assert_eq!(sequences, [9, 10]);
        assert_eq!(state.rules.len(), 10);
    }

    #[test]
    fn a_rule_graph_spells_out_with_empty_properties_reads_as_a_rule() {
        let fake = FakeGraph::start();
        fake.state().add_rule(json!({
            "displayName": "From Ada",
            "sequence": 1,
            "conditions": {
                "senderContains": ["ada"],
                "subjectContains": [],
                "importance": null,
                "withinSizeRange": {"minimumSize": 4, "maximumSize": null},
            },
            "actions": {"markAsRead": true, "delete": false, "forwardTo": [], "moveToFolder": null},
        }));
        let rules = open(&fake).rules().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(
            rules[0].conditions,
            vec![
                RuleCondition::From(contains("ada")),
                RuleCondition::LargerThan(4096),
            ]
        );
        assert_eq!(rules[0].actions, vec![RuleAction::MarkRead]);
    }

    /// Runs `set_rules` with `bad` after a good rule on a server that holds
    /// a rule already, and returns the error after checking nothing was
    /// sent or changed.
    fn refused(bad: ServerRule) -> RemoteError {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let old = session
            .set_rules(&[rule(
                vec![RuleCondition::From(contains("old"))],
                vec![RuleAction::MarkRead],
            )])
            .unwrap();
        let before = fake.state().requests.len();
        let rules_before = fake.state().rules.clone();
        let good = rule(
            vec![RuleCondition::Subject(contains("fine"))],
            vec![RuleAction::MarkRead],
        );
        let error = session.set_rules(&[old[0].clone(), good, bad]).unwrap_err();
        let state = fake.state();
        assert_eq!(state.requests.len(), before, "a request was sent");
        assert_eq!(state.rules, rules_before);
        error
    }

    #[test]
    fn a_rule_outlook_cannot_express_is_refused_before_anything_is_sent() {
        let mark = || vec![RuleAction::MarkRead];
        let seen = || vec![RuleCondition::HasAttachment];
        let any = |conditions: Vec<RuleCondition>| Rule {
            all: false,
            ..rule(conditions, mark())
        };
        let cases: Vec<(&str, ServerRule)> = vec![
            ("no name", named("  ", rule(seen(), mark()))),
            ("no action", rule(seen(), Vec::new())),
            ("flag", rule(seen(), vec![RuleAction::Flag])),
            (
                "move and delete",
                rule(
                    seen(),
                    vec![RuleAction::MoveTo(JUNK.to_owned()), RuleAction::Delete],
                ),
            ),
            (
                "two folders",
                rule(
                    seen(),
                    vec![
                        RuleAction::MoveTo(JUNK.to_owned()),
                        RuleAction::MoveTo(TRASH.to_owned()),
                    ],
                ),
            ),
            (
                "two copies",
                rule(
                    seen(),
                    vec![
                        RuleAction::CopyTo(JUNK.to_owned()),
                        RuleAction::CopyTo(TRASH.to_owned()),
                    ],
                ),
            ),
            (
                "no folder",
                rule(seen(), vec![RuleAction::MoveTo(String::new())]),
            ),
            (
                "no category",
                rule(seen(), vec![RuleAction::AddKeyword(" ".to_owned())]),
            ),
            (
                "any of two kinds",
                any(vec![
                    RuleCondition::From(contains("a")),
                    RuleCondition::Subject(contains("b")),
                ]),
            ),
            (
                "any of two ways to match",
                any(vec![
                    RuleCondition::From(contains("a@example.org")),
                    RuleCondition::From(is("b@example.org")),
                ]),
            ),
            (
                "any of with a negation",
                any(vec![
                    RuleCondition::From(contains("a")),
                    RuleCondition::From(not(contains("b"))),
                ]),
            ),
            (
                "any of with a size",
                any(vec![
                    RuleCondition::From(contains("a")),
                    RuleCondition::LargerThan(4096),
                ]),
            ),
            (
                "two conditions of a kind that both hold",
                rule(
                    vec![
                        RuleCondition::Subject(contains("a")),
                        RuleCondition::Subject(contains("b")),
                    ],
                    mark(),
                ),
            ),
            (
                "header",
                rule(
                    vec![RuleCondition::Header {
                        name: "List-Id".to_owned(),
                        value: contains("news"),
                    }],
                    mark(),
                ),
            ),
            (
                "whole subject",
                rule(vec![RuleCondition::Subject(is("hello"))], mark()),
            ),
            (
                "whole body",
                rule(vec![RuleCondition::Body(is("hello"))], mark()),
            ),
            (
                "whole sender that is not an address",
                rule(vec![RuleCondition::From(is("Ada Lovelace"))], mark()),
            ),
            (
                "empty text",
                rule(vec![RuleCondition::Subject(contains("  "))], mark()),
            ),
            (
                "smaller than a kilobyte",
                rule(vec![RuleCondition::SmallerThan(500)], mark()),
            ),
            (
                "two lower sizes",
                rule(
                    vec![RuleCondition::LargerThan(1), RuleCondition::LargerThan(2)],
                    mark(),
                ),
            ),
            (
                "two upper sizes",
                rule(
                    vec![
                        RuleCondition::SmallerThan(2048),
                        RuleCondition::SmallerThan(4096),
                    ],
                    mark(),
                ),
            ),
            (
                "size beyond Int32",
                rule(vec![RuleCondition::LargerThan(u64::MAX)], mark()),
            ),
            (
                "wildcard match",
                rule(
                    vec![RuleCondition::Subject(TextMatch {
                        how: MatchKind::Matches,
                        value: "a*".to_owned(),
                        negated: false,
                    })],
                    mark(),
                ),
            ),
            (
                "regular expression",
                rule(
                    vec![RuleCondition::From(TextMatch {
                        how: MatchKind::Regex,
                        value: "^a".to_owned(),
                        negated: false,
                    })],
                    mark(),
                ),
            ),
            (
                "envelope sender",
                rule(vec![RuleCondition::EnvelopeFrom(contains("a"))], mark()),
            ),
            (
                "envelope recipient",
                rule(vec![RuleCondition::EnvelopeTo(contains("a"))], mark()),
            ),
            (
                "spam score",
                rule(
                    vec![RuleCondition::SpamScore {
                        at_least: 5,
                        negated: false,
                    }],
                    mark(),
                ),
            ),
            (
                "virus",
                rule(vec![RuleCondition::Virus { negated: false }], mark()),
            ),
            (
                "duplicate",
                rule(
                    vec![RuleCondition::Duplicate {
                        header: None,
                        seconds: None,
                        negated: false,
                    }],
                    mark(),
                ),
            ),
            (
                "reject",
                rule(seen(), vec![RuleAction::Reject("no".to_owned())]),
            ),
            (
                "early reject",
                rule(seen(), vec![RuleAction::Ereject("no".to_owned())]),
            ),
            (
                "add header",
                rule(
                    seen(),
                    vec![RuleAction::AddHeader {
                        name: "X-Seen".to_owned(),
                        value: "yes".to_owned(),
                        last: false,
                    }],
                ),
            ),
            (
                "delete header",
                rule(
                    seen(),
                    vec![RuleAction::DeleteHeader {
                        name: "X-Seen".to_owned(),
                        value: None,
                    }],
                ),
            ),
            (
                "notify",
                rule(
                    seen(),
                    vec![RuleAction::Notify {
                        to: address("a@example.com"),
                        message: None,
                    }],
                ),
            ),
            (
                "discard and move",
                rule(
                    seen(),
                    vec![RuleAction::Discard, RuleAction::MoveTo(JUNK.to_owned())],
                ),
            ),
            (
                "discard and delete",
                rule(seen(), vec![RuleAction::Discard, RuleAction::Delete]),
            ),
        ];
        for (name, bad) in cases {
            let error = refused(bad);
            assert_eq!(
                error.kind,
                RemoteErrorKind::Unsupported,
                "{name}: {error:?}"
            );
        }
    }

    #[test]
    fn a_rule_listed_twice_is_refused_before_anything_is_sent() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let before = fake.state().requests.len();
        let twice = Rule {
            id: Some("same".to_owned()),
            ..rule(
                vec![RuleCondition::HasAttachment],
                vec![RuleAction::MarkRead],
            )
        };
        let error = session.set_rules(&[twice.clone(), twice]).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert_eq!(fake.state().requests.len(), before);
    }

    #[test]
    fn an_unchanged_list_costs_no_write_and_a_rule_without_a_known_id_is_created() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let first = session
            .set_rules(&[rule(
                vec![RuleCondition::From(contains("ada"))],
                vec![RuleAction::MarkRead],
            )])
            .unwrap();
        let mark = fake.state().requests.len();
        assert_eq!(session.set_rules(&first).unwrap(), first);
        assert!(fake.state().writes_since(mark).is_empty());

        let ghost = Rule {
            id: Some("ghost".to_owned()),
            ..rule(
                vec![RuleCondition::HasAttachment],
                vec![RuleAction::MarkRead],
            )
        };
        let both = [first[0].clone(), ghost];
        let stored = session.set_rules(&both).unwrap();
        assert_eq!(stored[0], first[0]);
        assert_ne!(stored[1].id.as_deref(), Some("ghost"));
        assert_eq!(fake.state().rules.len(), 2);
    }

    #[test]
    fn a_changed_rule_is_patched_in_place_and_what_it_no_longer_says_is_gone() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let first = session
            .set_rules(&[rule(
                vec![
                    RuleCondition::From(contains("ada")),
                    RuleCondition::HasAttachment,
                ],
                vec![
                    RuleAction::MarkRead,
                    RuleAction::Forward(address("boss@example.com")),
                ],
            )])
            .unwrap();
        let id = first[0].id.clone().unwrap();
        let mark = fake.state().requests.len();
        let edited = Rule {
            conditions: vec![RuleCondition::Subject(contains("invoice"))],
            actions: vec![RuleAction::MoveTo(JUNK.to_owned())],
            ..first[0].clone()
        };
        let stored = session.set_rules(&[edited]).unwrap();
        assert_eq!(stored[0].id, first[0].id);
        let state = fake.state();
        assert_eq!(
            state.writes_since(mark),
            [format!(
                "PATCH /v1.0/me/mailFolders/inbox/messageRules/{id}"
            )]
        );
        assert_eq!(
            state.rules[0]["conditions"],
            json!({"subjectContains": ["invoice"]})
        );
        assert_eq!(state.rules[0]["actions"], json!({"moveToFolder": JUNK}));
        drop(state);
        assert_eq!(session.rules().unwrap(), stored);

        // A rename and the switch alone are one patch each.
        let mark = fake.state().requests.len();
        let renamed = Rule {
            name: "Invoices".to_owned(),
            enabled: false,
            ..stored[0].clone()
        };
        let stored = session.set_rules(&[renamed]).unwrap();
        assert_eq!(stored[0].name, "Invoices");
        assert!(!stored[0].enabled);
        assert_eq!(fake.state().writes_since(mark).len(), 1);
    }

    #[test]
    fn a_rule_narrowed_in_outlook_is_not_written_anew_without_what_narrows_it() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let mut read = session
            .set_rules(&[
                rule(
                    vec![RuleCondition::HasAttachment],
                    vec![RuleAction::MarkRead],
                ),
                rule(
                    vec![RuleCondition::From(contains("ada"))],
                    vec![RuleAction::Delete],
                ),
            ])
            .unwrap();
        fake.state().rules[1]["conditions"]["importance"] = json!("low");
        let before = fake.state().rules.clone();
        let mark = fake.state().requests.len();

        // Saved from the list read before, with a change to the other rule.
        read[0].enabled = false;
        let error = session.set_rules(&read).unwrap_err();

        assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
        assert!(error.message.contains("reload"), "{}", error.message);
        let state = fake.state();
        assert_eq!(state.writes_since(mark), Vec::<String>::new());
        assert_eq!(state.rules, before);
    }

    #[test]
    fn rules_missing_from_the_list_are_deleted_and_unmodelled_ones_stay() {
        let fake = FakeGraph::start();
        let kept = fake.state().add_rule(json!({
            "displayName": "mine in Outlook", "sequence": 1,
            "conditions": {"headerContains": ["list"]}, "actions": {"markAsRead": true},
        }));
        let locked = fake.state().add_rule(json!({
            "displayName": "locked", "sequence": 2, "isReadOnly": true,
            "conditions": {"senderContains": ["a"]}, "actions": {"markAsRead": true},
        }));
        let mut session = open(&fake);
        let stored = session
            .set_rules(&[
                named(
                    "A",
                    rule(
                        vec![RuleCondition::HasAttachment],
                        vec![RuleAction::MarkRead],
                    ),
                ),
                named(
                    "B",
                    rule(vec![RuleCondition::HasAttachment], vec![RuleAction::Delete]),
                ),
            ])
            .unwrap();
        let mark = fake.state().requests.len();
        assert_eq!(session.set_rules(&stored[..1]).unwrap(), stored[..1]);
        let state = fake.state();
        assert_eq!(
            state.writes_since(mark),
            [format!(
                "DELETE /v1.0/me/mailFolders/inbox/messageRules/{}",
                stored[1].id.clone().unwrap()
            )]
        );
        assert_eq!(
            state.rule_ids(),
            [kept, locked, stored[0].id.clone().unwrap()]
        );
        drop(state);
        assert_eq!(session.set_rules(&[]).unwrap(), Vec::<ServerRule>::new());
        assert_eq!(fake.state().rules.len(), 2);
    }

    #[test]
    fn a_rule_that_does_what_it_did_keeps_the_words_it_has_in_outlook() {
        let fake = FakeGraph::start();
        let conditions = json!({"fromAddresses": [
            {"emailAddress": {"name": "Ada", "address": "Ada@Example.org"}},
        ]});
        // Outlook takes a move together with a deletion; FluxMail would not
        // write one.
        let actions = json!({"moveToFolder": JUNK, "delete": true});
        fake.state().add_rule(json!({
            "displayName": "mine in Outlook", "sequence": 3, "isEnabled": true,
            "conditions": conditions, "actions": actions,
        }));
        fake.state().add_rule(json!({
            "displayName": "stop here", "sequence": 4, "isEnabled": true,
            "conditions": {"senderContains": ["boss"]},
            "actions": {"stopProcessingRules": true},
        }));
        let mut session = open(&fake);
        let mut rules = session.rules().unwrap();
        rules[0].enabled = false;
        rules[1].conditions = vec![RuleCondition::From(contains("chief"))];
        let stored = session.set_rules(&rules).unwrap();
        assert!(!stored[0].enabled);
        let state = fake.state();
        assert_eq!(state.rules[0]["isEnabled"], false);
        assert_eq!(state.rules[0]["conditions"], conditions);
        assert_eq!(state.rules[0]["actions"], actions);
        assert_eq!(
            state.rules[1]["conditions"],
            json!({"senderContains": ["chief"]})
        );
        assert_eq!(
            state.rules[1]["actions"],
            json!({"stopProcessingRules": true})
        );
    }

    #[test]
    fn a_failure_undoes_the_rules_created_and_changed_so_far() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let first = session
            .set_rules(&[rule(
                vec![RuleCondition::From(contains("ada"))],
                vec![RuleAction::MarkRead],
            )])
            .unwrap();
        let before = fake.state().rules.clone();
        let edited = Rule {
            conditions: vec![RuleCondition::From(contains("grace"))],
            ..first[0].clone()
        };
        let fine = rule(
            vec![RuleCondition::HasAttachment],
            vec![RuleAction::MarkRead],
        );
        let lost = rule(
            vec![RuleCondition::HasAttachment],
            vec![RuleAction::MoveTo("no-such-folder".to_owned())],
        );
        let error = session.set_rules(&[edited, fine, lost]).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(
            error.message.contains("ErrorFolderNotFound"),
            "{}",
            error.message
        );
        assert_eq!(fake.state().rules, before);
        assert_eq!(session.rules().unwrap(), first);
    }

    #[test]
    fn more_rules_than_a_page_are_all_read() {
        let fake = FakeGraph::start();
        let mut session = open(&fake);
        let wanted: Vec<ServerRule> = (0..12)
            .map(|number| {
                named(
                    &format!("Rule {number}"),
                    rule(
                        vec![RuleCondition::From(contains(&format!("sender{number}")))],
                        vec![RuleAction::MarkRead],
                    ),
                )
            })
            .collect();
        let stored = session.set_rules(&wanted).unwrap();
        assert_eq!(stored.len(), 12);
        let mark = fake.state().requests.len();
        assert_eq!(session.rules().unwrap(), stored);
        assert!(fake.state().count("skiptoken") >= 1);
        assert!(fake.state().requests.len() > mark + 1);
    }

    #[test]
    fn a_shared_mailbox_has_its_own_rules() {
        let fake = FakeGraph::start();
        fake.state().shared.push("support@example.com".into());
        let mut session = open_mailbox(&fake, "support@example.com");
        let stored = session
            .set_rules(&[rule(
                vec![RuleCondition::HasAttachment],
                vec![RuleAction::MarkRead],
            )])
            .unwrap();
        assert_eq!(session.rules().unwrap(), stored);
        let state = fake.state();
        assert_eq!(
            state.count("/v1.0/users/support%40example.com/mailFolders/inbox/messageRules"),
            3
        );
        assert!(
            state
                .requests
                .iter()
                .all(|request| !request.target.contains("/me/"))
        );
    }
}
