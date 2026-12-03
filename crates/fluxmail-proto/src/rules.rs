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
    /// The envelope sender (`MAIL FROM`) as the receiving server saw it
    /// (Sieve `envelope :… "from"`).
    EnvelopeFrom(TextMatch),
    /// The envelope recipient the message was delivered to (`RCPT TO`; Sieve
    /// `envelope :… "to"`).
    EnvelopeTo(TextMatch),
    /// The message's spam score, 1 (certainly not spam) to 10 (certainly
    /// spam), is at least `at_least` (Sieve `spamtest`, RFC 5235). A message
    /// nobody tested has no score and never holds, negated or not.
    SpamScore {
        at_least: u8,
        /// The condition holds when the score is below `at_least`.
        #[serde(default)]
        negated: bool,
    },
    /// Whoever scans for viruses found one in the message, or suspects one
    /// (Sieve `virustest`, RFC 5235). A message nobody scanned never holds,
    /// negated or not.
    Virus {
        /// The condition holds when no virus was found.
        #[serde(default)]
        negated: bool,
    },
    /// The message was seen before (Sieve `duplicate`, RFC 7352): a message
    /// with the same unique id was delivered within `seconds`.
    Duplicate {
        /// The header whose value identifies a message; `None`: the
        /// `Message-ID`.
        #[serde(default)]
        header: Option<String>,
        /// How long an id is remembered, in seconds; `None`: as long as the
        /// host remembers by default (seven days where RFC 7352 says
        /// nothing else).
        #[serde(default)]
        seconds: Option<u32>,
        /// The condition holds when the message is new.
        #[serde(default)]
        negated: bool,
    },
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
    /// The text matches the value as a wildcard pattern, where `*` is any
    /// run of characters and `?` any one (Sieve `:matches`); a backslash
    /// takes the next character literally.
    Matches,
    /// The text matches the value as a regular expression (Sieve `:regex`).
    Regex,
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
    /// Refuses the message and tells its sender why (Sieve `reject`, RFC
    /// 5429): the text is the reason.
    Reject(String),
    /// Refuses the message while it is still being received, so that nobody
    /// has to bounce it (Sieve `ereject`, RFC 5429); the text is the reason.
    Ereject(String),
    /// Drops the message without a trace (Sieve `discard`), where `Delete`
    /// keeps it in the trash.
    Discard,
    /// Adds a header field, at the top or, with `last`, at the end of the
    /// header (Sieve `addheader`, RFC 5293).
    AddHeader {
        name: String,
        value: String,
        #[serde(default)]
        last: bool,
    },
    /// Removes the header fields called `name` (case-insensitive), or only
    /// those whose value matches (Sieve `deleteheader`, RFC 5293).
    DeleteHeader {
        name: String,
        #[serde(default)]
        value: Option<TextMatch>,
    },
    /// Tells the address that the message arrived, in a short message of its
    /// own (Sieve `notify` with a `mailto:` method, RFC 5435); `message` is
    /// its text.
    Notify {
        to: EmailAddress,
        #[serde(default)]
        message: Option<String>,
    },
    /// Sends the message on to the address and does not keep it (Sieve
    /// `redirect`), where `Forward` leaves a copy.
    Redirect(EmailAddress),
    /// Sends the message on as an attachment of a new message to the
    /// address, where `Forward` sends it on in the body (Outlook's "forward
    /// as attachment").
    ForwardAsAttachment(EmailAddress),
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
    /// How many seconds pass before the same sender gets another reply
    /// (Sieve `vacation-seconds`, RFC 6131); when set it takes the place of
    /// `days`, which is then `None`.
    #[serde(default)]
    pub seconds: Option<u32>,
    /// The folder a copy of every reply sent is filed in (Sieve `:fcc`,
    /// RFC 8580).
    #[serde(default)]
    pub fcc: Option<MailboxId>,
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

    #[test]
    fn the_newer_rule_parts_round_trip_and_older_json_still_reads() {
        let address = EmailAddress::parse("ada@example.com").unwrap();
        let rule: Rule = Rule {
            id: None,
            name: String::new(),
            enabled: true,
            all: true,
            conditions: vec![
                RuleCondition::EnvelopeFrom(TextMatch {
                    how: MatchKind::Regex,
                    value: "^a+@".to_owned(),
                    negated: false,
                }),
                RuleCondition::EnvelopeTo(TextMatch {
                    how: MatchKind::Matches,
                    value: "*@example.com".to_owned(),
                    negated: true,
                }),
                RuleCondition::SpamScore {
                    at_least: 5,
                    negated: false,
                },
                RuleCondition::Virus { negated: true },
                RuleCondition::Duplicate {
                    header: Some("X-Id".to_owned()),
                    seconds: Some(60),
                    negated: false,
                },
            ],
            actions: vec![
                RuleAction::Reject("no".to_owned()),
                RuleAction::Ereject("no".to_owned()),
                RuleAction::Discard,
                RuleAction::AddHeader {
                    name: "X-Seen".to_owned(),
                    value: "yes".to_owned(),
                    last: true,
                },
                RuleAction::DeleteHeader {
                    name: "X-Seen".to_owned(),
                    value: None,
                },
                RuleAction::Notify {
                    to: address.clone(),
                    message: Some("mail".to_owned()),
                },
                RuleAction::Redirect(address.clone()),
                RuleAction::ForwardAsAttachment(address),
            ],
            stop: false,
        };
        let json = serde_json::to_string(&rule).unwrap();
        assert_eq!(serde_json::from_str::<Rule>(&json).unwrap(), rule);

        // A reply stored before `seconds` and `fcc` existed has neither.
        let old = serde_json::json!({ "enabled": true, "text": "Away" });
        let vacation: Vacation = serde_json::from_value(old).unwrap();
        assert_eq!((vacation.seconds, vacation.fcc), (None, None));
    }
}
