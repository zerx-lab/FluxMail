//! Mail filter rules and the vacation auto-reply, as FluxMail models them
//! whatever keeps them: a Sieve script, the server's own rules (Gmail
//! filters, Outlook inbox rules) or the engine, for accounts whose server
//! has none.

use serde::{Deserialize, Serialize};

use crate::{EmailAddress, IdentityId, MailboxId};

/// One filter rule: when its conditions hold for an arriving message, its
/// actions apply, in order. `F` names a folder: a [`MailboxId`] between UI
/// and engine, the server's folder id between engine and server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule<F = MailboxId> {
    /// The server's id for the rule (Gmail filter, Outlook rule); `None` for
    /// a rule not yet stored, and for rules kept as a whole (a Sieve script,
    /// the engine's own list), whose position identifies them.
    #[serde(default)]
    pub id: Option<String>,
    /// What people call it; may be empty.
    pub name: String,
    /// A disabled rule is kept but not run.
    pub enabled: bool,
    /// Whether every condition must hold (`true`) or any one (`false`).
    pub all: bool,
    /// No condition: the rule applies to every message.
    pub conditions: Vec<RuleCondition>,
    pub actions: Vec<RuleAction<F>>,
    /// The rules after this one are not run for a message it applied to.
    pub stop: bool,
}

/// What a rule asks of a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RuleCondition {
    /// The sender's address or name.
    From(TextMatch),
    /// A `To` or `Cc` recipient's address or name.
    To(TextMatch),
    Subject(TextMatch),
    /// The text of the body.
    Body(TextMatch),
    /// Any header named `name` (case-insensitive).
    Header {
        name: String,
        value: TextMatch,
    },
    /// The whole message is larger than this many bytes.
    LargerThan(u64),
    /// The whole message is smaller than this many bytes.
    SmallerThan(u64),
    HasAttachment,
}

/// How a text condition matches. Letter case never matters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextMatch {
    pub how: MatchKind,
    pub value: String,
    /// The condition holds when the text does not match.
    #[serde(default)]
    pub negated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    /// The text holds the value.
    Contains,
    /// The text is the value.
    Is,
}

/// What a rule does with a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RuleAction<F = MailboxId> {
    /// Files the message in the folder instead of the inbox.
    MoveTo(F),
    /// Files a copy in the folder; the message stays where it is.
    CopyTo(F),
    MarkRead,
    Flag,
    /// Adds a keyword (IMAP keyword, Gmail or Outlook label/category).
    AddKeyword(String),
    /// Moves the message to the trash.
    Delete,
    /// Sends the message on to the address.
    Forward(EmailAddress),
}

/// Who runs an account's rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleHost {
    /// The mail server's own rules, set through its API (Gmail filters,
    /// Outlook inbox rules).
    Server,
    /// A Sieve script FluxMail keeps on the account's ManageSieve server.
    Sieve,
    /// Nothing runs rules for the account: its server has none and no
    /// ManageSieve server is set. Changing the rules is refused.
    Unavailable,
    /// The engine, on this device: the account's server has no rules and no
    /// ManageSieve server is set (an IMAP account without one, a POP3
    /// account). The engine applies the rules to mail that arrives while it
    /// runs, and sends the automatic reply itself, so **nothing runs while
    /// the app is closed**, and mail that arrived then is not filtered
    /// afterwards. Configure a ManageSieve server where the server offers one
    /// to have rules run all the time.
    Local,
}

/// An account's rules as its host keeps them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleSet {
    pub host: RuleHost,
    /// In the order the host runs them. Empty when the host holds rules
    /// FluxMail cannot show (see `editable`).
    pub rules: Vec<Rule>,
    /// Whether [`Command::SetRules`](crate::Command::SetRules) can change
    /// them. `false` when no host runs rules, and when the host's rules are
    /// not FluxMail's own: the account's active Sieve script was not written
    /// by FluxMail, and replacing it would destroy it.
    pub editable: bool,
}

/// The automatic reply sent while the account's owner is away.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Vacation {
    pub enabled: bool,
    /// `None` lets the server choose (often `Auto: ` and the subject).
    #[serde(default)]
    pub subject: Option<String>,
    pub text: String,
    /// The reply in HTML, where the server sends one.
    #[serde(default)]
    pub html: Option<String>,
    /// When replies start, seconds since the Unix epoch; `None`: at once.
    #[serde(default)]
    pub from: Option<i64>,
    /// When replies stop; `None`: until turned off.
    #[serde(default)]
    pub until: Option<i64>,
    /// How many days pass before the same sender gets another reply; `None`
    /// is one day. Whoever sends the reply (the server, a Sieve script, the
    /// engine) keeps the senders it has answered for that long.
    #[serde(default)]
    pub days: Option<u32>,
    /// The identity the reply goes out as (Sieve `:from`); `None` lets the
    /// server (or the engine) use the address the message was sent to.
    /// Every other identity of the account is an address the owner answers
    /// to (Sieve `:addresses`), so that mail only copied to the owner is
    /// not answered.
    #[serde(default)]
    pub identity: Option<IdentityId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_round_trips_through_json() {
        let rule = Rule {
            id: None,
            name: "Newsletters".to_owned(),
            enabled: true,
            all: false,
            conditions: vec![
                RuleCondition::From(TextMatch {
                    how: MatchKind::Contains,
                    value: "news@".to_owned(),
                    negated: false,
                }),
                RuleCondition::Header {
                    name: "List-Id".to_owned(),
                    value: TextMatch {
                        how: MatchKind::Is,
                        value: "x".to_owned(),
                        negated: true,
                    },
                },
                RuleCondition::LargerThan(1_000),
            ],
            actions: vec![RuleAction::MoveTo(MailboxId::new(4)), RuleAction::MarkRead],
            stop: true,
        };
        let json = serde_json::to_string(&rule).unwrap();
        assert_eq!(serde_json::from_str::<Rule>(&json).unwrap(), rule);
        let server: Rule<String> = Rule {
            actions: vec![RuleAction::CopyTo("Label_7".to_owned())],
            ..Rule {
                id: Some("f1".to_owned()),
                name: String::new(),
                enabled: true,
                all: true,
                conditions: Vec::new(),
                actions: Vec::new(),
                stop: false,
            }
        };
        let json = serde_json::to_string(&server).unwrap();
        assert_eq!(serde_json::from_str::<Rule<String>>(&json).unwrap(), server);
    }
}
