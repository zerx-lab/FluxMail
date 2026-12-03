//! Gmail filters (`users.settings.filters`) as FluxMail's rules.
//!
//! A filter is criteria (all of them must hold) and one action. Gmail has no
//! filter name, no off switch, no `any of` across criteria, no way for a
//! filter to stop the others (every matching filter runs) and no update: a
//! changed rule is created anew and the old filter deleted, so its id changes.
//! A rule Gmail cannot express is refused as
//! [`RemoteErrorKind::Unsupported`](fluxmail_engine::RemoteErrorKind) before
//! anything changes. A name is dropped (stored rules come back with an empty
//! one), and the filters come back in the order Gmail lists them.
//!
//! Conditions:
//!
//! - `From`, `To` and `Subject` fill the `from`, `to` and `subject` criteria;
//!   a second one of a kind goes into `query` as `from:"…"`. Gmail matches
//!   words and phrases, never a whole field, so only `Contains` is
//!   expressible; `Is` is accepted for `From` and `To` when the value is a
//!   full address, which Gmail matches as a whole, and such a value reads
//!   back as `Is`.
//! - `Body` is a quoted phrase in `query`. `Header` is limited to the
//!   headers Gmail has search operators for: `List-Id` (`list:`), `Cc`,
//!   `Bcc` and `Delivered-To` (`deliveredto:`).
//! - A negated condition goes into `negatedQuery`; several are wrapped in
//!   braces (Gmail's OR), which negates each of them.
//! - `LargerThan` and `SmallerThan` fill `size` and `sizeComparison`; a
//!   second size goes into `query` as `larger:N` or `smaller:N`.
//!   `HasAttachment` is `hasAttachment`.
//! - Text cannot hold a double quote or a control character.
//!
//! Actions (Gmail allows one user label per filter):
//!
//! - `MoveTo` a user label adds it and removes `INBOX`; `MoveTo` All Mail
//!   removes `INBOX` alone (archive); `MoveTo` Trash is `Delete`. Gmail
//!   cannot file into the inbox, Spam or any other system label.
//! - `CopyTo` a user label adds it. `AddKeyword` adds the user label of that
//!   name, which must exist; a label added without removing `INBOX` reads
//!   back as `CopyTo`.
//! - `MarkRead` removes `UNREAD`, `Flag` adds `STARRED`, `Delete` adds
//!   `TRASH`, `Forward` sets `forward` (one address; Gmail refuses one the
//!   account has not verified, and the error says so).
//!
//! Filters made elsewhere that use anything else (other labels or queries,
//! `excludeChats`) are not rules: they are left out of [`rules`] and left
//! alone by [`set_rules`].

use std::collections::{BTreeSet, HashSet};

use fluxmail_engine::{RemoteError, ServerRule};
use fluxmail_proto::{EmailAddress, MatchKind, Rule, RuleAction, RuleCondition, TextMatch};
use serde::{Deserialize, Serialize};

use crate::folders::{ALL, user_labels};
use crate::http::{Http, protocol, segment, unsupported};

const INBOX: &str = "INBOX";
const TRASH: &str = "TRASH";
const UNREAD: &str = "UNREAD";
const STARRED: &str = "STARRED";

/// Labels Gmail owns; any other id is the account's own label.
const SYSTEM: [&str; 9] = [
    INBOX,
    "SPAM",
    TRASH,
    UNREAD,
    STARRED,
    "IMPORTANT",
    "SENT",
    "DRAFT",
    "CHAT",
];

fn is_system(id: &str) -> bool {
    SYSTEM.contains(&id) || id.starts_with("CATEGORY_")
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Criteria {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    negated_query: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    has_attachment: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    exclude_chats: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size_comparison: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Action {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    add_label_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    remove_label_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    forward: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Filter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default)]
    criteria: Criteria,
    #[serde(default)]
    action: Action,
}

impl Filter {
    /// The filter without its id and with its label lists sorted: two
    /// filters that do the same thing are equal.
    fn normalized(&self) -> Self {
        let sorted = |ids: &[String]| {
            ids.iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        Self {
            id: None,
            criteria: self.criteria.clone(),
            action: Action {
                add_label_ids: sorted(&self.action.add_label_ids),
                remove_label_ids: sorted(&self.action.remove_label_ids),
                forward: self.action.forward.clone(),
            },
        }
    }
}

#[derive(Deserialize)]
struct Filters {
    #[serde(default)]
    filter: Vec<Filter>,
}

fn filter_path(id: &str) -> String {
    format!("/settings/filters/{}", segment(id))
}

fn list(http: &Http) -> Result<Vec<Filter>, RemoteError> {
    Ok(http.get::<Filters>("/settings/filters")?.filter)
}

/// The account's filters that are rules, in the order Gmail lists them.
pub(crate) fn rules(http: &Http) -> Result<Vec<ServerRule>, RemoteError> {
    Ok(list(http)?.iter().filter_map(rule_of).collect())
}

/// Makes the account's rule filters the ones in `rules`: see the module
/// documentation for what changes an id. Filters that are not rules stay.
/// A failure while creating undoes the filters created so far; the old
/// filters go only after every new one exists.
pub(crate) fn set_rules(http: &Http, rules: &[ServerRule]) -> Result<Vec<ServerRule>, RemoteError> {
    let mut seen = HashSet::new();
    for id in rules.iter().filter_map(|rule| rule.id.as_deref()) {
        if !seen.insert(id) {
            return Err(protocol("a rule is listed twice"));
        }
    }
    let labels = if rules
        .iter()
        .any(|rule| rule.actions.iter().any(names_a_label))
    {
        user_labels(http)?
    } else {
        Vec::new()
    };
    let wanted = rules
        .iter()
        .map(|rule| filter_of(rule, &labels))
        .collect::<Result<Vec<_>, _>>()?;

    let existing = list(http)?;
    // The filters that are rules, with what each does, and whether a wanted
    // rule has taken it over.
    let mut known: Vec<Known<'_>> = existing
        .iter()
        .filter(|filter| rule_of(filter).is_some())
        .map(|filter| Known {
            filter,
            does: filter.normalized(),
            claimed: false,
        })
        .collect();

    let mut stored = Vec::with_capacity(rules.len());
    let mut created: Vec<String> = Vec::new();
    for (rule, filter) in rules.iter().zip(&wanted) {
        let does = filter.normalized();
        let by_id = rule.id.as_deref().and_then(|id| {
            known.iter().position(|current| {
                !current.claimed && current.filter.id.as_deref() == Some(id) && current.does == does
            })
        });
        // A filter that already does this serves, whatever its id: creating
        // a duplicate is refused by Gmail.
        let adopted = by_id.or_else(|| {
            known
                .iter()
                .position(|current| !current.claimed && current.does == does)
        });
        let outcome = match adopted.and_then(|at| known.get_mut(at)) {
            Some(current) => {
                current.claimed = true;
                rule_of(current.filter)
                    .ok_or_else(|| protocol("a Gmail filter stopped being a rule"))
            }
            None => create(http, filter).and_then(|id| {
                created.push(id.clone());
                rule_of(&Filter {
                    id: Some(id),
                    ..filter.clone()
                })
                .ok_or_else(|| protocol("Gmail created a filter that is not a rule"))
            }),
        };
        match outcome {
            Ok(stored_rule) => stored.push(stored_rule),
            Err(error) => {
                for id in &created {
                    http.delete_optional(&filter_path(id)).ok();
                }
                return Err(error);
            }
        }
    }

    for current in &known {
        if !current.claimed
            && let Some(id) = current.filter.id.as_deref()
        {
            http.delete_optional(&filter_path(id))?;
        }
    }
    Ok(stored)
}

/// A filter of the account that is a rule.
struct Known<'a> {
    filter: &'a Filter,
    /// What it does, for comparing with what a rule asks.
    does: Filter,
    claimed: bool,
}

/// Creates the filter and returns its id.
fn create(http: &Http, filter: &Filter) -> Result<String, RemoteError> {
    let body = serde_json::to_value(filter).map_err(|error| protocol(error.to_string()))?;
    http.post::<Filter>("/settings/filters", &body)?
        .id
        .ok_or_else(|| protocol("Gmail created a filter without an id"))
}

fn names_a_label(action: &RuleAction<String>) -> bool {
    matches!(
        action,
        RuleAction::MoveTo(_) | RuleAction::CopyTo(_) | RuleAction::AddKeyword(_)
    )
}

// ---- rule to filter ------------------------------------------------------

/// The text of a condition, trimmed. `address`: the field is a sender or a
/// recipient, where `Is` with a full address is a match Gmail can make.
fn text(how: &TextMatch, address: bool) -> Result<&str, RemoteError> {
    let value = how.value.trim();
    if value.is_empty() {
        return Err(unsupported("Gmail cannot match empty text"));
    }
    if value.chars().any(|c| c == '"' || c.is_control()) {
        return Err(unsupported(
            "Gmail filters cannot match text with a double quote or a control character",
        ));
    }
    match how.how {
        MatchKind::Contains => Ok(value),
        MatchKind::Is if address && EmailAddress::parse(value).is_ok() => Ok(value),
        MatchKind::Is => Err(unsupported(
            "Gmail matches words and phrases, not a whole field: use contains (a full address can be matched with is)",
        )),
        MatchKind::Matches | MatchKind::Regex => Err(unsupported(
            "Gmail matches words and phrases: it has no wildcard patterns and no regular expressions",
        )),
    }
}

fn term(operator: Option<&str>, value: &str) -> String {
    match operator {
        Some(operator) => format!("{operator}:\"{value}\""),
        None => format!("\"{value}\""),
    }
}

/// The search operator of a header Gmail can search.
fn header_operator(name: &str) -> Result<&'static str, RemoteError> {
    match name.trim().to_ascii_lowercase().as_str() {
        "list-id" => Ok("list"),
        "cc" => Ok("cc"),
        "bcc" => Ok("bcc"),
        "delivered-to" => Ok("deliveredto"),
        _ => Err(unsupported(format!(
            "Gmail filters cannot search the {name} header"
        ))),
    }
}

fn header_name(operator: &str) -> Option<&'static str> {
    match operator {
        "list" => Some("List-Id"),
        "cc" => Some("Cc"),
        "bcc" => Some("Bcc"),
        "deliveredto" => Some("Delivered-To"),
        _ => None,
    }
}

/// Where the conditions of a filter go: the criteria with a field of their
/// own, and the `query` and `negatedQuery` terms.
struct Terms {
    criteria: Criteria,
    query: Vec<String>,
    negated: Vec<String>,
}

impl Terms {
    /// A sender, recipient or subject: the criterion of its own when it is
    /// free, else a term.
    fn field(
        &mut self,
        slot: fn(&mut Criteria) -> &mut Option<String>,
        operator: &str,
        how: &TextMatch,
        address: bool,
    ) -> Result<(), RemoteError> {
        let value = text(how, address)?;
        let field = slot(&mut self.criteria);
        if how.negated {
            self.negated.push(term(Some(operator), value));
        } else if field.is_none() {
            *field = Some(value.to_owned());
        } else {
            self.query.push(term(Some(operator), value));
        }
        Ok(())
    }

    fn term(&mut self, operator: Option<&str>, how: &TextMatch) -> Result<(), RemoteError> {
        let term = term(operator, text(how, false)?);
        if how.negated {
            self.negated.push(term);
        } else {
            self.query.push(term);
        }
        Ok(())
    }

    fn size(&mut self, comparison: &str, bytes: u64) {
        if self.criteria.size.is_none() {
            self.criteria.size = Some(bytes);
            self.criteria.size_comparison = Some(comparison.to_owned());
        } else {
            self.query.push(format!("{comparison}:{bytes}"));
        }
    }
}

fn criteria_of(rule: &ServerRule) -> Result<Criteria, RemoteError> {
    if rule.conditions.is_empty() {
        return Err(unsupported("a Gmail filter needs at least one criterion"));
    }
    if !rule.all && rule.conditions.len() > 1 {
        return Err(unsupported(
            "Gmail filters match only when every criterion holds, not any one of several",
        ));
    }
    let mut terms = Terms {
        criteria: Criteria::default(),
        query: Vec::new(),
        negated: Vec::new(),
    };
    for condition in &rule.conditions {
        match condition {
            RuleCondition::From(how) => terms.field(|c| &mut c.from, "from", how, true)?,
            RuleCondition::To(how) => terms.field(|c| &mut c.to, "to", how, true)?,
            RuleCondition::Subject(how) => {
                terms.field(|c| &mut c.subject, "subject", how, false)?;
            }
            RuleCondition::Body(how) => terms.term(None, how)?,
            RuleCondition::Header { name, value } => {
                terms.term(Some(header_operator(name)?), value)?;
            }
            RuleCondition::LargerThan(bytes) => terms.size("larger", *bytes),
            RuleCondition::SmallerThan(bytes) => terms.size("smaller", *bytes),
            RuleCondition::HasAttachment => terms.criteria.has_attachment = true,
            RuleCondition::EnvelopeFrom(_) | RuleCondition::EnvelopeTo(_) => {
                return Err(unsupported(
                    "Gmail filters cannot read the envelope of a message",
                ));
            }
            RuleCondition::SpamScore { .. } | RuleCondition::Virus { .. } => {
                return Err(unsupported(
                    "Gmail filters cannot test the spam score or the virus verdict of a message",
                ));
            }
            RuleCondition::Duplicate { .. } => {
                return Err(unsupported(
                    "Gmail filters cannot tell whether a message came before",
                ));
            }
        }
    }
    let Terms {
        mut criteria,
        query,
        negated,
    } = terms;
    criteria.query = (!query.is_empty()).then(|| query.join(" "));
    criteria.negated_query = match negated.as_slice() {
        [] => None,
        [only] => Some(only.clone()),
        many => Some(format!("{{{}}}", many.join(" "))),
    };
    Ok(criteria)
}

/// Where a rule sends a message, by the server's folder id.
enum Destination<'a> {
    AllMail,
    Trash,
    Label(&'a str),
}

fn destination<'a>(
    id: &'a str,
    labels: &[(String, String)],
) -> Result<Destination<'a>, RemoteError> {
    if id == ALL {
        Ok(Destination::AllMail)
    } else if id == TRASH {
        Ok(Destination::Trash)
    } else if labels.iter().any(|(label, _)| label == id) {
        Ok(Destination::Label(id))
    } else if is_system(id) {
        Err(unsupported(format!(
            "Gmail filters cannot file a message in {id}"
        )))
    } else {
        Err(protocol("the Gmail label no longer exists"))
    }
}

fn action_of(rule: &ServerRule, labels: &[(String, String)]) -> Result<Action, RemoteError> {
    if rule.actions.is_empty() {
        return Err(unsupported("a Gmail filter needs at least one action"));
    }
    let mut add = BTreeSet::new();
    let mut remove = BTreeSet::new();
    let mut user_labels = BTreeSet::new();
    let mut forward = None;
    let mut moved = false;
    for action in &rule.actions {
        match action {
            RuleAction::MoveTo(id) => {
                if std::mem::replace(&mut moved, true) {
                    return Err(unsupported("a message cannot be moved to two folders"));
                }
                match destination(id, labels)? {
                    Destination::AllMail => {
                        remove.insert(INBOX);
                    }
                    Destination::Trash => {
                        add.insert(TRASH);
                    }
                    Destination::Label(id) => {
                        remove.insert(INBOX);
                        add.insert(id);
                        user_labels.insert(id);
                    }
                }
            }
            RuleAction::CopyTo(id) => match destination(id, labels)? {
                Destination::Label(id) => {
                    add.insert(id);
                    user_labels.insert(id);
                }
                Destination::AllMail | Destination::Trash => {
                    return Err(unsupported(
                        "Gmail filters cannot copy a message into All Mail or the trash",
                    ));
                }
            },
            RuleAction::MarkRead => {
                remove.insert(UNREAD);
            }
            RuleAction::Flag => {
                add.insert(STARRED);
            }
            RuleAction::AddKeyword(name) => {
                let Some((id, _)) = labels.iter().find(|(_, label)| label == name) else {
                    return Err(unsupported(format!(
                        "Gmail has no label named {name}; create it first"
                    )));
                };
                add.insert(id.as_str());
                user_labels.insert(id.as_str());
            }
            RuleAction::Delete => {
                add.insert(TRASH);
            }
            RuleAction::Forward(address) => {
                if forward.replace(address.as_str().to_owned()).is_some() {
                    return Err(unsupported("a Gmail filter forwards to one address"));
                }
            }
            RuleAction::Reject(_) | RuleAction::Ereject(_) => {
                return Err(unsupported(
                    "Gmail filters cannot refuse a message and tell its sender",
                ));
            }
            RuleAction::Discard => {
                return Err(unsupported(
                    "Gmail filters cannot drop a message without a trace: use delete for the trash",
                ));
            }
            RuleAction::AddHeader { .. } | RuleAction::DeleteHeader { .. } => {
                return Err(unsupported(
                    "Gmail filters cannot change a message's header",
                ));
            }
            RuleAction::Notify { .. } => {
                return Err(unsupported(
                    "Gmail filters cannot send a notification about a message",
                ));
            }
            RuleAction::Redirect(_) => {
                return Err(unsupported(
                    "Gmail keeps every message it forwards: use forward",
                ));
            }
            RuleAction::ForwardAsAttachment(_) => {
                return Err(unsupported(
                    "Gmail filters cannot forward a message as an attachment: use forward",
                ));
            }
        }
    }
    if user_labels.len() > 1 {
        return Err(unsupported("a Gmail filter applies one label"));
    }
    let owned = |ids: BTreeSet<&str>| ids.into_iter().map(str::to_owned).collect();
    Ok(Action {
        add_label_ids: owned(add),
        remove_label_ids: owned(remove),
        forward,
    })
}

/// The filter that does what `rule` says, or why Gmail cannot.
fn filter_of(rule: &ServerRule, labels: &[(String, String)]) -> Result<Filter, RemoteError> {
    if !rule.enabled {
        return Err(unsupported(
            "Gmail filters cannot be switched off; delete the filter instead",
        ));
    }
    if rule.stop {
        return Err(unsupported(
            "Gmail runs every matching filter; a filter cannot stop the others",
        ));
    }
    Ok(Filter {
        id: None,
        criteria: criteria_of(rule)?,
        action: action_of(rule, labels)?,
    })
}

// ---- filter to rule ------------------------------------------------------

/// One term of a query: `operator:"value"`, `operator:value` or `"value"`.
struct Term<'a> {
    operator: Option<&'a str>,
    value: &'a str,
}

/// The terms of a query written the way this module writes them; `None`
/// for anything else (groups, `OR`, `-term`, other quoting).
fn terms(query: &str) -> Option<Vec<Term<'_>>> {
    let mut rest = query.trim();
    let mut found = Vec::new();
    while !rest.is_empty() {
        let name_len = rest
            .find(|c: char| !c.is_ascii_lowercase())
            .unwrap_or(rest.len());
        let (operator, body) = match rest.get(name_len..).and_then(|tail| tail.strip_prefix(':')) {
            Some(body) if name_len > 0 => (rest.get(..name_len), body),
            _ => (None, rest),
        };
        let (value, tail) = if let Some(quoted) = body.strip_prefix('"') {
            quoted.split_once('"')?
        } else if operator.is_some() {
            let end = body
                .find(|c: char| !(c.is_ascii_alphanumeric() || "@._+-".contains(c)))
                .unwrap_or(body.len());
            if end == 0 {
                return None;
            }
            (body.get(..end)?, body.get(end..)?)
        } else {
            return None;
        };
        if value.is_empty() || !(tail.is_empty() || tail.starts_with(char::is_whitespace)) {
            return None;
        }
        found.push(Term { operator, value });
        rest = tail.trim_start();
    }
    Some(found)
}

fn text_match(value: &str, address: bool, negated: bool) -> TextMatch {
    TextMatch {
        how: if address && EmailAddress::parse(value).is_ok() {
            MatchKind::Is
        } else {
            MatchKind::Contains
        },
        value: value.to_owned(),
        negated,
    }
}

fn condition_of(term: &Term<'_>, negated: bool) -> Option<RuleCondition> {
    let value = term.value;
    Some(match term.operator {
        None => RuleCondition::Body(text_match(value, false, negated)),
        Some("from") => RuleCondition::From(text_match(value, true, negated)),
        Some("to") => RuleCondition::To(text_match(value, true, negated)),
        Some("subject") => RuleCondition::Subject(text_match(value, false, negated)),
        Some("larger") if !negated => RuleCondition::LargerThan(value.parse().ok()?),
        Some("smaller") if !negated => RuleCondition::SmallerThan(value.parse().ok()?),
        Some(operator) => RuleCondition::Header {
            name: header_name(operator)?.to_owned(),
            value: text_match(value, false, negated),
        },
    })
}

fn present(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|value| !value.is_empty())
}

fn conditions_of(criteria: &Criteria) -> Option<Vec<RuleCondition>> {
    if criteria.exclude_chats {
        return None;
    }
    let mut conditions = Vec::new();
    if let Some(from) = present(&criteria.from) {
        conditions.push(RuleCondition::From(text_match(from, true, false)));
    }
    if let Some(to) = present(&criteria.to) {
        conditions.push(RuleCondition::To(text_match(to, true, false)));
    }
    if let Some(subject) = present(&criteria.subject) {
        conditions.push(RuleCondition::Subject(text_match(subject, false, false)));
    }
    if let Some(query) = present(&criteria.query) {
        for term in terms(query)? {
            conditions.push(condition_of(&term, false)?);
        }
    }
    match (criteria.size, criteria.size_comparison.as_deref()) {
        (None, _) => {}
        (Some(bytes), Some("larger")) => conditions.push(RuleCondition::LargerThan(bytes)),
        (Some(bytes), Some("smaller")) => conditions.push(RuleCondition::SmallerThan(bytes)),
        _ => return None,
    }
    if criteria.has_attachment {
        conditions.push(RuleCondition::HasAttachment);
    }
    if let Some(negated) = present(&criteria.negated_query) {
        let negated = negated.trim();
        let inner = negated
            .strip_prefix('{')
            .and_then(|rest| rest.strip_suffix('}'))
            .unwrap_or(negated);
        for term in terms(inner)? {
            conditions.push(condition_of(&term, true)?);
        }
    }
    (!conditions.is_empty()).then_some(conditions)
}

fn actions_of(action: &Action) -> Option<Vec<RuleAction<String>>> {
    let add: BTreeSet<&str> = action.add_label_ids.iter().map(String::as_str).collect();
    let remove: BTreeSet<&str> = action.remove_label_ids.iter().map(String::as_str).collect();
    let (mut starred, mut trash) = (false, false);
    let mut labels = Vec::new();
    for id in &add {
        match *id {
            STARRED => starred = true,
            TRASH => trash = true,
            id if is_system(id) => return None,
            id => labels.push(id),
        }
    }
    let (mut archive, mut read) = (false, false);
    for id in &remove {
        match *id {
            INBOX => archive = true,
            UNREAD => read = true,
            _ => return None,
        }
    }
    let mut actions = Vec::new();
    for (at, id) in labels.iter().enumerate() {
        let id = (*id).to_owned();
        actions.push(if archive && at == 0 {
            RuleAction::MoveTo(id)
        } else {
            RuleAction::CopyTo(id)
        });
    }
    if archive && labels.is_empty() && !trash {
        actions.push(RuleAction::MoveTo(ALL.to_owned()));
    }
    if read {
        actions.push(RuleAction::MarkRead);
    }
    if starred {
        actions.push(RuleAction::Flag);
    }
    if trash {
        actions.push(RuleAction::Delete);
    }
    if let Some(address) = present(&action.forward) {
        actions.push(RuleAction::Forward(EmailAddress::parse(address).ok()?));
    }
    (!actions.is_empty()).then_some(actions)
}

/// The rule a filter stands for; `None` for a filter that does more than a
/// rule can say.
fn rule_of(filter: &Filter) -> Option<ServerRule> {
    Some(Rule {
        id: Some(filter.id.clone()?),
        name: String::new(),
        enabled: true,
        all: true,
        conditions: conditions_of(&filter.criteria)?,
        actions: actions_of(&filter.action)?,
        stop: false,
    })
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::{RemoteErrorKind, StoreSession};
    use serde_json::{Value, json};

    use super::*;
    use crate::Session;
    use crate::fake::FakeGmail;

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

    fn header(name: &str, value: TextMatch) -> RuleCondition {
        RuleCondition::Header {
            name: name.to_owned(),
            value,
        }
    }

    fn rule(conditions: Vec<RuleCondition>, actions: Vec<RuleAction<String>>) -> ServerRule {
        Rule {
            id: None,
            name: "a name Gmail cannot keep".to_owned(),
            enabled: true,
            all: true,
            conditions,
            actions,
            stop: false,
        }
    }

    fn move_to(id: &str) -> RuleAction<String> {
        RuleAction::MoveTo(id.to_owned())
    }

    fn copy_to(id: &str) -> RuleAction<String> {
        RuleAction::CopyTo(id.to_owned())
    }

    /// The `criteria` and `action` of every filter the server holds.
    fn stored(fake: &FakeGmail) -> Vec<(Value, Value)> {
        fake.state()
            .filters
            .iter()
            .map(|filter| (filter["criteria"].clone(), filter["action"].clone()))
            .collect()
    }

    /// Sets `rule` on a fresh server and returns what the server holds.
    fn written(rule: ServerRule) -> (Value, Value) {
        let fake = FakeGmail::start();
        Session::new(fake.http()).set_rules(&[rule]).unwrap();
        let mut filters = stored(&fake);
        assert_eq!(filters.len(), 1);
        filters.remove(0)
    }

    #[test]
    fn gmail_runs_rules_and_the_vacation_responder() {
        let fake = FakeGmail::start();
        let features = Session::new(fake.http()).features();
        assert!(features.rules && features.vacation);
    }

    #[test]
    fn senders_recipients_subjects_attachments_and_sizes_fill_their_criteria() {
        let (criteria, action) = written(rule(
            vec![
                RuleCondition::From(contains("ada")),
                RuleCondition::To(contains("me@example.com")),
                RuleCondition::Subject(contains("  invoice  ")),
                RuleCondition::HasAttachment,
                RuleCondition::LargerThan(1000),
            ],
            vec![move_to("Label_1")],
        ));
        assert_eq!(
            criteria,
            json!({"from": "ada", "to": "me@example.com", "subject": "invoice",
                "hasAttachment": true, "size": 1000, "sizeComparison": "larger"})
        );
        assert_eq!(
            action,
            json!({"addLabelIds": ["Label_1"], "removeLabelIds": ["INBOX"]})
        );
    }

    #[test]
    fn body_headers_and_a_second_condition_of_a_kind_go_into_the_query() {
        let (criteria, action) = written(rule(
            vec![
                RuleCondition::Body(contains("quarterly report")),
                header("list-id", contains("news.example.org")),
                RuleCondition::From(contains("a")),
                RuleCondition::From(contains("b")),
                RuleCondition::SmallerThan(500),
                RuleCondition::LargerThan(10),
                header("Delivered-To", contains("me@example.com")),
            ],
            vec![copy_to("Label_2"), RuleAction::MarkRead, RuleAction::Flag],
        ));
        assert_eq!(
            criteria,
            json!({"from": "a", "size": 500, "sizeComparison": "smaller",
                "query": "\"quarterly report\" list:\"news.example.org\" from:\"b\" larger:10 deliveredto:\"me@example.com\""})
        );
        assert_eq!(
            action,
            json!({"addLabelIds": ["Label_2", "STARRED"], "removeLabelIds": ["UNREAD"]})
        );
    }

    #[test]
    fn negated_conditions_go_into_the_negated_query_and_several_are_grouped() {
        let (criteria, _) = written(rule(
            vec![RuleCondition::Subject(not(contains("lunch")))],
            vec![RuleAction::MarkRead],
        ));
        assert_eq!(criteria, json!({"negatedQuery": "subject:\"lunch\""}));

        let (criteria, _) = written(rule(
            vec![
                RuleCondition::From(contains("boss")),
                RuleCondition::Subject(not(contains("lunch"))),
                RuleCondition::Body(not(contains("unsubscribe"))),
                header("Cc", not(contains("team@example.com"))),
            ],
            vec![RuleAction::MarkRead],
        ));
        assert_eq!(
            criteria,
            json!({"from": "boss", "negatedQuery":
                "{subject:\"lunch\" \"unsubscribe\" cc:\"team@example.com\"}"})
        );
    }

    #[test]
    fn a_full_address_may_be_matched_whole_and_reads_back_as_is() {
        let fake = FakeGmail::start();
        let mut session = Session::new(fake.http());
        let stored = session
            .set_rules(&[rule(
                vec![
                    RuleCondition::From(is("ada@example.org")),
                    RuleCondition::To(contains("example.org")),
                    RuleCondition::Subject(contains("ada@example.org")),
                ],
                vec![RuleAction::Flag],
            )])
            .unwrap();
        assert_eq!(
            stored[0].conditions,
            vec![
                RuleCondition::From(is("ada@example.org")),
                RuleCondition::To(contains("example.org")),
                RuleCondition::Subject(contains("ada@example.org")),
            ]
        );
    }

    #[test]
    fn each_action_maps_to_label_changes() {
        let action = |actions| written(rule(vec![RuleCondition::HasAttachment], actions)).1;
        assert_eq!(
            action(vec![move_to("ALL")]),
            json!({"removeLabelIds": ["INBOX"]})
        );
        assert_eq!(
            action(vec![move_to("TRASH")]),
            json!({"addLabelIds": ["TRASH"]})
        );
        assert_eq!(
            action(vec![RuleAction::Delete]),
            json!({"addLabelIds": ["TRASH"]})
        );
        assert_eq!(
            action(vec![RuleAction::AddKeyword("Receipts".to_owned())]),
            json!({"addLabelIds": ["Label_2"]})
        );
        // The same label named twice is one label.
        assert_eq!(
            action(vec![
                copy_to("Label_1"),
                RuleAction::AddKeyword("Work".to_owned())
            ]),
            json!({"addLabelIds": ["Label_1"]})
        );
        assert_eq!(
            action(vec![RuleAction::Forward(
                EmailAddress::parse("boss@example.com").unwrap()
            )]),
            json!({"forward": "boss@example.com"})
        );
    }

    #[test]
    fn rules_read_back_in_the_form_gmail_can_keep() {
        let fake = FakeGmail::start();
        let mut session = Session::new(fake.http());
        let stored = session
            .set_rules(&[
                rule(
                    vec![
                        RuleCondition::From(contains("ada")),
                        RuleCondition::Body(contains("quarterly report")),
                        header("List-Id", contains("news")),
                        RuleCondition::SmallerThan(500),
                        RuleCondition::LargerThan(10),
                        RuleCondition::HasAttachment,
                        RuleCondition::Subject(not(contains("lunch"))),
                    ],
                    vec![
                        move_to("Label_1"),
                        RuleAction::MarkRead,
                        RuleAction::Flag,
                        RuleAction::Delete,
                        RuleAction::Forward(EmailAddress::parse("boss@example.com").unwrap()),
                    ],
                ),
                rule(
                    vec![RuleCondition::To(contains("me"))],
                    vec![move_to("ALL")],
                ),
                rule(
                    vec![RuleCondition::To(contains("you"))],
                    vec![RuleAction::AddKeyword("Receipts".to_owned())],
                ),
            ])
            .unwrap();
        let expected = vec![
            Rule {
                id: Some("filter-1".to_owned()),
                name: String::new(),
                enabled: true,
                all: true,
                conditions: vec![
                    RuleCondition::From(contains("ada")),
                    RuleCondition::Body(contains("quarterly report")),
                    header("List-Id", contains("news")),
                    RuleCondition::LargerThan(10),
                    RuleCondition::SmallerThan(500),
                    RuleCondition::HasAttachment,
                    RuleCondition::Subject(not(contains("lunch"))),
                ],
                actions: vec![
                    move_to("Label_1"),
                    RuleAction::MarkRead,
                    RuleAction::Flag,
                    RuleAction::Delete,
                    RuleAction::Forward(EmailAddress::parse("boss@example.com").unwrap()),
                ],
                stop: false,
            },
            Rule {
                id: Some("filter-2".to_owned()),
                conditions: vec![RuleCondition::To(contains("me"))],
                actions: vec![move_to("ALL")],
                ..rule(Vec::new(), Vec::new())
            },
            Rule {
                id: Some("filter-3".to_owned()),
                conditions: vec![RuleCondition::To(contains("you"))],
                actions: vec![copy_to("Label_2")],
                ..rule(Vec::new(), Vec::new())
            },
        ];
        let expected: Vec<ServerRule> = expected
            .into_iter()
            .map(|rule| Rule {
                name: String::new(),
                ..rule
            })
            .collect();
        assert_eq!(stored.len(), expected.len());
        for (stored, expected) in stored.iter().zip(&expected) {
            assert_eq!(stored, expected);
        }
        assert_eq!(session.rules().unwrap(), expected);
    }

    fn refused(rule: ServerRule) -> RemoteError {
        let fake = FakeGmail::start();
        fake.state().add_filter(
            "old",
            json!({"from": "old@example.org"}),
            json!({"removeLabelIds": ["UNREAD"]}),
        );
        let good = self::rule(
            vec![RuleCondition::Subject(contains("fine"))],
            vec![RuleAction::Flag],
        );
        let error = Session::new(fake.http())
            .set_rules(&[good, rule])
            .unwrap_err();
        assert!(
            fake.state().changes().is_empty(),
            "changed: {:?}",
            fake.state().changes()
        );
        assert_eq!(fake.state().filter_ids(), ["old"]);
        error
    }

    #[test]
    fn a_rule_gmail_cannot_express_is_refused_before_anything_changes() {
        let any = |conditions: Vec<RuleCondition>| Rule {
            all: false,
            ..rule(conditions, vec![RuleAction::Flag])
        };
        let flag = || vec![RuleAction::Flag];
        let seen = || vec![RuleCondition::HasAttachment];
        let cases: Vec<(&str, ServerRule)> = vec![
            (
                "switched off",
                Rule {
                    enabled: false,
                    ..rule(seen(), flag())
                },
            ),
            (
                "stop",
                Rule {
                    stop: true,
                    ..rule(seen(), flag())
                },
            ),
            (
                "any of two",
                any(vec![
                    RuleCondition::From(contains("a")),
                    RuleCondition::Subject(contains("b")),
                ]),
            ),
            ("no condition", rule(Vec::new(), flag())),
            ("no action", rule(seen(), Vec::new())),
            (
                "whole subject",
                rule(vec![RuleCondition::Subject(is("hello"))], flag()),
            ),
            (
                "partial address, is",
                rule(vec![RuleCondition::From(is("example.org"))], flag()),
            ),
            (
                "whole body",
                rule(vec![RuleCondition::Body(is("hello"))], flag()),
            ),
            (
                "double quote",
                rule(vec![RuleCondition::Body(contains("say \"hi\""))], flag()),
            ),
            (
                "empty text",
                rule(vec![RuleCondition::Subject(contains("   "))], flag()),
            ),
            (
                "header without an operator",
                rule(vec![header("X-Spam-Flag", contains("yes"))], flag()),
            ),
            (
                "whole header",
                rule(vec![header("List-Id", is("news.example.org"))], flag()),
            ),
            ("into the inbox", rule(seen(), vec![move_to("INBOX")])),
            ("into spam", rule(seen(), vec![move_to("SPAM")])),
            ("copy to all mail", rule(seen(), vec![copy_to("ALL")])),
            ("copy to the trash", rule(seen(), vec![copy_to("TRASH")])),
            (
                "two folders",
                rule(seen(), vec![move_to("Label_1"), move_to("Label_2")]),
            ),
            (
                "two labels",
                rule(seen(), vec![move_to("Label_1"), copy_to("Label_2")]),
            ),
            (
                "label that does not exist",
                rule(seen(), vec![RuleAction::AddKeyword("Nope".to_owned())]),
            ),
            (
                "two forwards",
                rule(
                    seen(),
                    vec![
                        RuleAction::Forward(EmailAddress::parse("a@example.org").unwrap()),
                        RuleAction::Forward(EmailAddress::parse("b@example.org").unwrap()),
                    ],
                ),
            ),
            (
                "wildcard pattern",
                rule(
                    vec![RuleCondition::Subject(TextMatch {
                        how: MatchKind::Matches,
                        value: "a*".to_owned(),
                        negated: false,
                    })],
                    flag(),
                ),
            ),
            (
                "regular expression",
                rule(
                    vec![RuleCondition::Subject(TextMatch {
                        how: MatchKind::Regex,
                        value: "^a".to_owned(),
                        negated: false,
                    })],
                    flag(),
                ),
            ),
            (
                "envelope sender",
                rule(vec![RuleCondition::EnvelopeFrom(contains("a"))], flag()),
            ),
            (
                "envelope recipient",
                rule(vec![RuleCondition::EnvelopeTo(contains("a"))], flag()),
            ),
            (
                "spam score",
                rule(
                    vec![RuleCondition::SpamScore {
                        at_least: 5,
                        negated: false,
                    }],
                    flag(),
                ),
            ),
            (
                "virus verdict",
                rule(vec![RuleCondition::Virus { negated: false }], flag()),
            ),
            (
                "duplicate",
                rule(
                    vec![RuleCondition::Duplicate {
                        header: None,
                        seconds: None,
                        negated: false,
                    }],
                    flag(),
                ),
            ),
            (
                "reject",
                rule(seen(), vec![RuleAction::Reject("No.".to_owned())]),
            ),
            (
                "ereject",
                rule(seen(), vec![RuleAction::Ereject("No.".to_owned())]),
            ),
            ("discard", rule(seen(), vec![RuleAction::Discard])),
            (
                "add header",
                rule(
                    seen(),
                    vec![RuleAction::AddHeader {
                        name: "X-Flux".to_owned(),
                        value: "1".to_owned(),
                        last: false,
                    }],
                ),
            ),
            (
                "delete header",
                rule(
                    seen(),
                    vec![RuleAction::DeleteHeader {
                        name: "X-Flux".to_owned(),
                        value: None,
                    }],
                ),
            ),
            (
                "notify",
                rule(
                    seen(),
                    vec![RuleAction::Notify {
                        to: EmailAddress::parse("a@example.org").unwrap(),
                        message: None,
                    }],
                ),
            ),
            (
                "redirect",
                rule(
                    seen(),
                    vec![RuleAction::Redirect(
                        EmailAddress::parse("a@example.org").unwrap(),
                    )],
                ),
            ),
            (
                "forward as attachment",
                rule(
                    seen(),
                    vec![RuleAction::ForwardAsAttachment(
                        EmailAddress::parse("a@example.org").unwrap(),
                    )],
                ),
            ),
        ];
        for (name, rule) in cases {
            let error = refused(rule);
            assert_eq!(
                error.kind,
                RemoteErrorKind::Unsupported,
                "{name}: {error:?}"
            );
        }
    }

    #[test]
    fn a_folder_that_is_gone_is_not_an_unsupported_rule() {
        let error = refused(rule(
            vec![RuleCondition::HasAttachment],
            vec![move_to("Label_99")],
        ));
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn a_rule_listed_twice_is_refused() {
        let fake = FakeGmail::start();
        let mut session = Session::new(fake.http());
        let stored = session
            .set_rules(&[rule(
                vec![RuleCondition::HasAttachment],
                vec![RuleAction::Flag],
            )])
            .unwrap();
        let again = vec![stored[0].clone(), stored[0].clone()];
        let before = fake.state().changes().len();
        let error = session.set_rules(&again).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert_eq!(fake.state().changes().len(), before);
    }

    #[test]
    fn a_changed_rule_is_created_before_the_old_filter_is_deleted() {
        let fake = FakeGmail::start();
        let mut session = Session::new(fake.http());
        let first = session
            .set_rules(&[rule(
                vec![RuleCondition::From(contains("ada"))],
                vec![RuleAction::Flag],
            )])
            .unwrap();
        let edited = Rule {
            conditions: vec![RuleCondition::From(contains("grace"))],
            ..first[0].clone()
        };
        let second = session.set_rules(&[edited]).unwrap();
        assert_eq!(second[0].id.as_deref(), Some("filter-2"));
        assert_eq!(
            fake.state().changes(),
            [
                "POST /settings/filters",
                "POST /settings/filters",
                "DELETE /settings/filters/filter-1"
            ]
        );
        assert_eq!(fake.state().filter_ids(), ["filter-2"]);
        assert_eq!(session.rules().unwrap(), second);
    }

    #[test]
    fn an_unchanged_rule_keeps_its_filter() {
        let fake = FakeGmail::start();
        let mut session = Session::new(fake.http());
        let first = session
            .set_rules(&[rule(
                vec![RuleCondition::From(contains("ada"))],
                vec![RuleAction::Flag],
            )])
            .unwrap();
        let again = session.set_rules(&first).unwrap();
        assert_eq!(again, first);
        assert_eq!(fake.state().changes(), ["POST /settings/filters"]);
    }

    #[test]
    fn a_filter_that_already_does_it_serves_instead_of_a_duplicate() {
        let fake = FakeGmail::start();
        fake.state().add_filter(
            "web",
            json!({"from": "ada"}),
            json!({"addLabelIds": ["STARRED"]}),
        );
        let stored = Session::new(fake.http())
            .set_rules(&[rule(
                vec![RuleCondition::From(contains("ada"))],
                vec![RuleAction::Flag],
            )])
            .unwrap();
        assert_eq!(stored[0].id.as_deref(), Some("web"));
        assert!(fake.state().changes().is_empty());
    }

    #[test]
    fn rules_missing_from_the_list_are_deleted_and_other_filters_are_left_alone() {
        let fake = FakeGmail::start();
        {
            let mut state = fake.state();
            state.add_filter(
                "mine",
                json!({"from": "ada"}),
                json!({"addLabelIds": ["STARRED"]}),
            );
            // Not rules: another label, an OR group, a chat filter.
            state.add_filter(
                "important",
                json!({"from": "ada"}),
                json!({"addLabelIds": ["IMPORTANT"]}),
            );
            state.add_filter(
                "group",
                json!({"query": "{from:ada from:grace}"}),
                json!({"addLabelIds": ["STARRED"]}),
            );
            state.add_filter(
                "chats",
                json!({"from": "ada", "excludeChats": true}),
                json!({"addLabelIds": ["STARRED"]}),
            );
        }
        let mut session = Session::new(fake.http());
        let listed = session.rules().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id.as_deref(), Some("mine"));

        assert_eq!(session.set_rules(&[]).unwrap(), Vec::<ServerRule>::new());
        assert_eq!(fake.state().filter_ids(), ["important", "group", "chats"]);
    }

    #[test]
    fn a_failed_creation_removes_the_filters_made_before_it() {
        let fake = FakeGmail::start();
        let mut session = Session::new(fake.http());
        let first = session
            .set_rules(&[rule(
                vec![RuleCondition::From(contains("ada"))],
                vec![RuleAction::Flag],
            )])
            .unwrap();
        let error = session
            .set_rules(&[
                rule(
                    vec![RuleCondition::From(contains("grace"))],
                    vec![RuleAction::Flag],
                ),
                rule(
                    vec![RuleCondition::From(contains("alan"))],
                    vec![RuleAction::Forward(
                        EmailAddress::parse("stranger@example.net").unwrap(),
                    )],
                ),
            ])
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(
            error.message.contains("Invalid forwarding address"),
            "{}",
            error.message
        );
        assert_eq!(fake.state().filter_ids(), ["filter-1"]);
        assert_eq!(session.rules().unwrap(), first);
    }
}
