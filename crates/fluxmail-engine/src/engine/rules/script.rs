//! The Sieve script FluxMail keeps on an account's ManageSieve server for
//! its filter rules and its automatic reply, and the way back from the
//! script to them.
//!
//! The script is written to be read back by this module and by nothing
//! else: [`parse`] understands the layout [`generate`] writes, not Sieve in
//! general, and refuses (`None`) anything else, so a script somebody else
//! wrote or edited is never mistaken for FluxMail's.
//!
//! ```text
//! # FluxMail rules v1
//! # Written by FluxMail. ...
//!
//! require ["fileinto", "imap4flags", "vacation"];
//!
//! # vacation
//! if true {
//!     vacation :days 1 :addresses ["ada@example.com"] :handle "fluxmail" :subject "Away" "Back on Monday.";
//! }
//!
//! # rule "Invoices"
//! if allof (header :contains "subject" "invoice", size :over 100000) {
//!     addflag "\\Seen";
//!     fileinto "Invoices";
//!     stop;
//! }
//! ```
//!
//! What the script says, and where it reads back differently from what was
//! written (the meaning is the same):
//!
//! * A rule is one `if` after a `# rule "<name>"` comment, in order. A
//!   disabled rule keeps its tests and actions under `allof (false, ...)`.
//!   `allof`/`anyof` carry [`Rule::all`]; a rule without conditions tests
//!   `true`, and reads back with `all` set.
//! * `From` and `To` that must contain a value test the whole header (name
//!   and address): `header :contains "from"` and `header :contains
//!   ["to", "cc"]`. When they must be a value they test the address:
//!   `address :is`. A header condition named `Subject` or `From` (contains)
//!   reads back as `Subject` or `From`.
//! * `Body` is `body :text`; sizes are `size :over` and `size :under`.
//! * `HasAttachment` is `header :mime :anychild :contains
//!   "content-disposition" "attachment"` where the server offers the `mime`
//!   extension; elsewhere it is `header :contains "content-type"
//!   "multipart/mixed"`, which also matches mixed mail without a file.
//! * Letter case never matters: where the server has the
//!   `i;unicode-casemap` comparator the tests use it, else Sieve's default
//!   `i;ascii-casemap`, which folds ASCII letters only.
//! * Actions that change flags come first (`addflag` changes what later
//!   `fileinto` and the implicit keep store); the others follow in their
//!   order. `Delete` files into the account's trash folder, and so does a
//!   `MoveTo` that names it: both read back as `Delete`. `Forward` is
//!   `redirect :copy`, so the message stays where it is, as it does when the
//!   server runs a forwarding rule of its own.
//! * The automatic reply comes first, so that no `stop` of a rule keeps it
//!   from answering. `currentdate` tests compare against UTC. It is written
//!   with the account's identities as `:addresses` (the addresses its owner
//!   answers to), the chosen identity as `:from`, and a `:handle`, so that
//!   the server keeps the senders it answered whatever the text becomes;
//!   `:days` is [`Vacation::days`] (one without it, which reads back as
//!   none). A `:from` that is no identity's address reads back as no
//!   identity.
//! * Where the server has the `mailbox` extension, `fileinto` carries
//!   `:create`, so that a folder the server lacks is made instead of the
//!   mail landing in the inbox.
//! * Line breaks in text read back as `\n`.
//! * Where the server names folders by id (JMAP), a `fileinto` is `fileinto
//!   :mailboxid "<id>" "<id>"` (RFC 9042, [`Naming::MailboxId`]) and the script
//!   requires `mailboxid`; the id, not a name, is what a rule reads back as
//!   its folder. A script names its folders one way only.

use std::collections::{BTreeMap, BTreeSet};
use std::iter::Peekable;
use std::vec::IntoIter;

use fluxmail_proto::{
    EmailAddress, IdentityId, MatchKind, RuleAction, RuleCondition, TextMatch, Vacation,
};

use crate::calendar::{iso8601_utc, parse_iso8601_utc};
use crate::{ServerRule, SieveCapabilities};

/// The name of the script FluxMail keeps its rules in.
pub const SCRIPT_NAME: &str = "fluxmail";

const HEADER: &str = "# FluxMail rules v1";
const NOTE: &str = "# Written by FluxMail. Change the rules in FluxMail: edits made to this script elsewhere are not kept.";
const UNICODE_CASEMAP: &str = "i;unicode-casemap";
const UNICODE_CASEMAP_EXTENSION: &str = "comparator-i;unicode-casemap";
const BOUNDARY: &str = "fluxmail-alternative";
const SEEN: &str = "\\Seen";
const FLAGGED: &str = "\\Flagged";
/// How many days the automatic reply waits before it answers a sender again
/// when the person set none: one, as `Vacation::days` says.
pub(super) const DEFAULT_DAYS: u32 = 1;
/// What the script's `vacation` command is called, so that the server keeps
/// the senders it answered by it, whatever the reply's text becomes.
const HANDLE: &str = "fluxmail";

/// What a script holds: the rules, folders named as the server's Sieve names
/// them (UTF-8), and the automatic reply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Script {
    pub rules: Vec<ServerRule>,
    pub vacation: Vacation,
}

/// Why a script cannot be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The server's Sieve lacks something the script needs.
    Unsupported(String),
    /// A rule or the reply holds something that cannot be written in Sieve.
    Invalid(String),
}

/// How a script names the folders it files mail in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Naming {
    /// By the folder's name, as ManageSieve servers take it:
    /// `fileinto "Invoices"`.
    Name,
    /// By the folder's server id, which survives a rename (RFC 9042, the
    /// `mailboxid` extension), as JMAP servers name folders:
    /// `fileinto :mailboxid "id" "id"`. The positional name RFC 9042 still
    /// demands is the id again: a server that finds no folder with that id
    /// falls back to a folder of that name, which does not exist, so the
    /// message stays where it is rather than land in a wrong folder.
    MailboxId,
}

/// What a script is written and read against about its account.
#[derive(Debug, Clone, Copy)]
pub struct Account<'a> {
    /// The trash folder, which `Delete` files into: its name, or its id
    /// where the script names folders by [`Naming::MailboxId`].
    pub trash: Option<&'a str>,
    /// The account's identities with their addresses: the addresses its
    /// owner answers to (`:addresses`), and the ones the automatic reply
    /// can go out as (`:from`). Empty where the server keeps no identities.
    pub identities: &'a [(IdentityId, String)],
}

/// Writes `script` as the server's Sieve takes it, with CRLF line breaks.
pub fn generate(
    script: &Script,
    capabilities: &SieveCapabilities,
    account: &Account<'_>,
) -> Result<String, Refusal> {
    generate_with(script, capabilities, account, Naming::Name)
}

/// [`generate`] with folders named as `naming` says.
pub fn generate_with(
    script: &Script,
    capabilities: &SieveCapabilities,
    account: &Account<'_>,
    naming: Naming,
) -> Result<String, Refusal> {
    let mut writer = Writer {
        capabilities,
        naming,
        account,
        extensions: BTreeSet::new(),
    };
    let mut body = String::new();
    if script.vacation != Vacation::default() {
        writer.vacation(&script.vacation, &mut body)?;
    }
    for rule in &script.rules {
        writer.rule(rule, &mut body)?;
    }
    let mut text = format!("{HEADER}\n{NOTE}\n");
    if !writer.extensions.is_empty() {
        let names: Vec<String> = writer
            .extensions
            .iter()
            .map(|extension| format!("\"{extension}\""))
            .collect();
        text.push_str(&format!("\nrequire [{}];\n", names.join(", ")));
    }
    if !body.is_empty() {
        text.push('\n');
        text.push_str(&body);
    }
    Ok(text.replace('\n', "\r\n"))
}

struct Writer<'a> {
    capabilities: &'a SieveCapabilities,
    naming: Naming,
    account: &'a Account<'a>,
    /// What the script has to `require`.
    extensions: BTreeSet<&'static str>,
}

impl Writer<'_> {
    /// ` :create` where the server's Sieve has the `mailbox` extension, so
    /// that filing mail in a folder the server lacks makes it instead of
    /// falling back to the inbox; nothing where it has not.
    fn create(&mut self) -> &'static str {
        if self.capabilities.supports("mailbox") {
            self.extensions.insert("mailbox");
            " :create"
        } else {
            ""
        }
    }

    /// Notes that the script needs `extension` for `who`, or refuses when the
    /// server lacks it.
    fn need(&mut self, extension: &'static str, who: &str) -> Result<(), Refusal> {
        if self.capabilities.supports(extension) {
            self.extensions.insert(extension);
            Ok(())
        } else {
            Err(Refusal::Unsupported(format!(
                "the server's Sieve does not support the {extension:?} extension, which {who} needs"
            )))
        }
    }

    /// The comparator argument of a text test: Unicode-aware case folding
    /// where the server has it.
    fn comparator(&mut self) -> String {
        if self.capabilities.supports(UNICODE_CASEMAP_EXTENSION) {
            self.extensions.insert(UNICODE_CASEMAP_EXTENSION);
            format!(" :comparator \"{UNICODE_CASEMAP}\"")
        } else {
            String::new()
        }
    }

    fn rule(&mut self, rule: &ServerRule, out: &mut String) -> Result<(), Refusal> {
        let who = if rule.name.is_empty() {
            "an unnamed rule".to_owned()
        } else {
            format!("the rule {:?}", rule.name)
        };
        let mut tests = Vec::with_capacity(rule.conditions.len());
        for condition in &rule.conditions {
            tests.push(self.condition(condition, &who)?);
        }
        let test = group(rule.all, &tests);
        let test = if rule.enabled {
            test
        } else {
            format!("allof (false, {test})")
        };

        let forwards = rule
            .actions
            .iter()
            .filter(|action| matches!(action, RuleAction::Forward(_)))
            .count();
        if let Some(most) = self.capabilities.max_redirects
            && forwards > usize::try_from(most).unwrap_or(usize::MAX)
        {
            return Err(Refusal::Unsupported(format!(
                "the server's Sieve lets a script forward a message {most} times at most, and {who} forwards it {forwards} times"
            )));
        }
        let mut flags = Vec::new();
        let mut others = Vec::new();
        for action in &rule.actions {
            match action {
                RuleAction::MarkRead => flags.push(self.flag(SEEN, &who)?),
                RuleAction::Flag => flags.push(self.flag(FLAGGED, &who)?),
                RuleAction::AddKeyword(keyword) => {
                    if !super::super::flags::is_keyword(keyword) {
                        return Err(Refusal::Invalid(format!(
                            "{keyword:?} is not a valid keyword (in {who})"
                        )));
                    }
                    flags.push(self.flag(keyword, &who)?);
                }
                RuleAction::MoveTo(folder) => {
                    self.need("fileinto", &who)?;
                    others.push(self.fileinto(false, true, folder, &who)?);
                }
                RuleAction::CopyTo(folder) => {
                    self.need("fileinto", &who)?;
                    self.need("copy", &who)?;
                    others.push(self.fileinto(true, true, folder, &who)?);
                }
                RuleAction::Delete => {
                    self.need("fileinto", &who)?;
                    let trash = self.account.trash.ok_or_else(|| {
                        Refusal::Invalid(format!(
                            "the account has no trash folder for {who} to move mail to"
                        ))
                    })?;
                    others.push(self.fileinto(false, false, trash, &who)?);
                }
                RuleAction::Forward(address) => {
                    self.need("copy", &who)?;
                    others.push(format!("redirect :copy {};", quote(address.as_str())?));
                }
            }
        }

        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!(
            "# rule {}\nif {test} {{\n",
            json_string(&rule.name)
        ));
        for line in flags.iter().chain(&others) {
            out.push_str(&format!("    {line}\n"));
        }
        if rule.stop {
            out.push_str("    stop;\n");
        }
        out.push_str("}\n");
        Ok(())
    }

    /// A `fileinto` of `folder`, which `naming` says how to name. With
    /// `create`, and where the server has `mailbox`, a folder named by name
    /// is made when it is missing (`:create`); one named by id exists
    /// already.
    fn fileinto(
        &mut self,
        copy: bool,
        create: bool,
        folder: &str,
        who: &str,
    ) -> Result<String, Refusal> {
        let copy = if copy { " :copy" } else { "" };
        Ok(match self.naming {
            Naming::Name => {
                let create = if create { self.create() } else { "" };
                format!("fileinto{copy}{create} {};", quote(folder)?)
            }
            Naming::MailboxId => {
                self.need("mailboxid", who)?;
                let id = quote(folder)?;
                format!("fileinto{copy} :mailboxid {id} {id};")
            }
        })
    }

    fn flag(&mut self, flag: &str, who: &str) -> Result<String, Refusal> {
        self.need("imap4flags", who)?;
        Ok(format!("addflag {};", quote(flag)?))
    }

    fn condition(&mut self, condition: &RuleCondition, who: &str) -> Result<String, Refusal> {
        match condition {
            RuleCondition::From(text) => {
                let test = match text.how {
                    MatchKind::Contains => "header",
                    MatchKind::Is => "address",
                };
                self.text_test(test, "\"from\"", text)
            }
            RuleCondition::To(text) => {
                let test = match text.how {
                    MatchKind::Contains => "header",
                    MatchKind::Is => "address",
                };
                self.text_test(test, "[\"to\", \"cc\"]", text)
            }
            RuleCondition::Subject(text) => self.text_test("header", "\"subject\"", text),
            RuleCondition::Header { name, value } => {
                if name.is_empty()
                    || !name
                        .chars()
                        .all(|ch| ch.is_ascii_graphic() && ch != ':' && ch != '"' && ch != '\\')
                {
                    return Err(Refusal::Invalid(format!(
                        "{name:?} is not a header name (in {who})"
                    )));
                }
                self.text_test("header", &quote(name)?, value)
            }
            RuleCondition::Body(text) => {
                self.need("body", who)?;
                let comparator = self.comparator();
                let how = how(text.how);
                let test = format!("body{comparator} {how} :text {}", quote(&text.value)?);
                Ok(negate(text.negated, test))
            }
            RuleCondition::LargerThan(size) => Ok(format!("size :over {}", number(*size, who)?)),
            RuleCondition::SmallerThan(size) => Ok(format!("size :under {}", number(*size, who)?)),
            RuleCondition::HasAttachment => {
                if self.capabilities.supports("mime") {
                    self.need("mime", who)?;
                    Ok(
                        "header :mime :anychild :contains \"content-disposition\" \"attachment\""
                            .to_owned(),
                    )
                } else {
                    Ok("header :contains \"content-type\" \"multipart/mixed\"".to_owned())
                }
            }
        }
    }

    /// `test` (`header` or `address`) of the header(s) `names` (already a
    /// Sieve string or string list) against `text`.
    fn text_test(&mut self, test: &str, names: &str, text: &TextMatch) -> Result<String, Refusal> {
        let comparator = self.comparator();
        let how = how(text.how);
        let test = format!("{test}{comparator} {how} {names} {}", quote(&text.value)?);
        Ok(negate(text.negated, test))
    }

    fn vacation(&mut self, vacation: &Vacation, out: &mut String) -> Result<(), Refusal> {
        let who = "the automatic reply";
        self.need("vacation", who)?;
        let mut tests = Vec::new();
        for (bound, relation) in [(vacation.from, "ge"), (vacation.until, "lt")] {
            let Some(seconds) = bound else {
                continue;
            };
            self.need("date", who)?;
            self.need("relational", who)?;
            let stamp = iso8601_utc(seconds).ok_or_else(|| {
                Refusal::Invalid(format!(
                    "the automatic reply's date {seconds} is outside the years 0000 to 9999"
                ))
            })?;
            tests.push(format!(
                "currentdate :zone \"+0000\" :value \"{relation}\" \"iso8601\" \"{stamp}\""
            ));
        }
        let test = group(true, &tests);
        let test = if vacation.enabled {
            test
        } else {
            format!("allof (false, {test})")
        };
        let days = vacation.days.unwrap_or(DEFAULT_DAYS);
        let mut command = format!("vacation :days {days}");
        let addresses: Vec<String> = self
            .account
            .identities
            .iter()
            .map(|(_, address)| quote(address))
            .collect::<Result<_, _>>()?;
        if !addresses.is_empty() {
            command.push_str(&format!(" :addresses [{}]", addresses.join(", ")));
        }
        if let Some(id) = vacation.identity {
            let (_, address) = self
                .account
                .identities
                .iter()
                .find(|(candidate, _)| *candidate == id)
                .ok_or_else(|| {
                    Refusal::Invalid(
                        "the automatic reply goes out as an identity the account does not have"
                            .to_owned(),
                    )
                })?;
            command.push_str(&format!(" :from {}", quote(address)?));
        }
        command.push_str(&format!(" :handle {}", quote(HANDLE)?));
        if let Some(subject) = &vacation.subject {
            command.push_str(&format!(" :subject {}", quote(subject)?));
        }
        let reason = match &vacation.html {
            Some(html) => {
                command.push_str(" :mime");
                quote(&alternative(&vacation.text, html))?
            }
            None => quote(&vacation.text)?,
        };
        out.push_str(&format!(
            "# vacation\nif {test} {{\n    {command} {reason};\n}}\n"
        ));
        Ok(())
    }
}

/// `allof`/`anyof` of `tests`, `true` for none.
fn group(all: bool, tests: &[String]) -> String {
    if tests.is_empty() {
        "true".to_owned()
    } else {
        format!(
            "{} ({})",
            if all { "allof" } else { "anyof" },
            tests.join(", ")
        )
    }
}

fn negate(negated: bool, test: String) -> String {
    if negated { format!("not {test}") } else { test }
}

fn how(how: MatchKind) -> &'static str {
    match how {
        MatchKind::Contains => ":contains",
        MatchKind::Is => ":is",
    }
}

/// A size as a Sieve number, which servers hold in 32 bits.
fn number(size: u64, who: &str) -> Result<u32, Refusal> {
    u32::try_from(size).map_err(|_| {
        Refusal::Invalid(format!(
            "a size of {size} bytes is more than Sieve can compare (in {who})"
        ))
    })
}

/// `text` as a Sieve quoted string, line breaks as `\n`. Sieve has no
/// room for control characters other than tab and line breaks.
fn quote(text: &str) -> Result<String, Refusal> {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for ch in text.replace("\r\n", "\n").replace('\r', "\n").chars() {
        match ch {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(ch);
            }
            '\n' | '\t' => quoted.push(ch),
            ch if ch.is_control() => {
                return Err(Refusal::Invalid(format!(
                    "{text:?} holds a control character, which Sieve scripts cannot"
                )));
            }
            ch => quoted.push(ch),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

/// `text` as a JSON string: one line, whatever it holds.
fn json_string(text: &str) -> String {
    let mut json = String::with_capacity(text.len() + 2);
    json.push('"');
    for ch in text.chars() {
        match ch {
            '"' => json.push_str("\\\""),
            '\\' => json.push_str("\\\\"),
            '\n' => json.push_str("\\n"),
            '\r' => json.push_str("\\r"),
            '\t' => json.push_str("\\t"),
            ch if ch.is_control() => json.push_str(&format!("\\u{:04x}", u32::from(ch))),
            ch => json.push(ch),
        }
    }
    json.push('"');
    json
}

/// The reason of a `:mime` vacation: the text and the HTML as alternatives.
fn alternative(text: &str, html: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let html = html.replace("\r\n", "\n").replace('\r', "\n");
    let mut boundary = BOUNDARY.to_owned();
    let mut attempt = 0_u32;
    while text.contains(&format!("--{boundary}")) || html.contains(&format!("--{boundary}")) {
        attempt = attempt.saturating_add(1);
        boundary = format!("{BOUNDARY}-{attempt}");
    }
    format!(
        "Content-Type: multipart/alternative; boundary=\"{boundary}\"\n\n\
         --{boundary}\n\
         Content-Type: text/plain; charset=utf-8\n\
         Content-Transfer-Encoding: 8bit\n\n\
         {text}\n\
         --{boundary}\n\
         Content-Type: text/html; charset=utf-8\n\
         Content-Transfer-Encoding: 8bit\n\n\
         {html}\n\
         --{boundary}--"
    )
}

/// The text and the HTML of a `:mime` vacation reason written by
/// [`alternative`].
fn split_alternative(reason: &str) -> Option<(String, String)> {
    let (headers, body) = reason.split_once("\n\n")?;
    let boundary = headers
        .strip_prefix("Content-Type: multipart/alternative; boundary=\"")?
        .strip_suffix('"')?;
    let rest = body.strip_prefix(&format!("--{boundary}\n"))?;
    let (plain, rest) = rest.split_once(&format!("\n--{boundary}\n"))?;
    let html = rest.strip_suffix(&format!("\n--{boundary}--"))?;
    let (plain_headers, text) = plain.split_once("\n\n")?;
    let (html_headers, html) = html.split_once("\n\n")?;
    plain_headers
        .starts_with("Content-Type: text/plain")
        .then_some(())?;
    html_headers
        .starts_with("Content-Type: text/html")
        .then_some(())?;
    Some((text.to_owned(), html.to_owned()))
}

// ------------------------------------------------------------------ parse

/// What FluxMail's own script says; `None` for any script it did not
/// write in the layout [`generate`] gives. The account's trash folder is
/// the one a `fileinto` of which reads as `Delete`.
pub fn parse(content: &str, account: &Account<'_>) -> Option<Script> {
    parse_with(content, account, Naming::Name)
}

/// [`parse`] for a script that names folders as `naming` says (what
/// [`generate_with`] wrote). A `fileinto` that names its folder the other
/// way is not FluxMail's.
pub fn parse_with(content: &str, account: &Account<'_>, naming: Naming) -> Option<Script> {
    let text = content.replace("\r\n", "\n");
    let rest = text.strip_prefix(HEADER)?;
    if !(rest.is_empty() || rest.starts_with('\n')) {
        return None;
    }
    let commands = Parser {
        tokens: tokens(&text)?.into_iter().peekable(),
    }
    .commands(false)?;
    let mut script = Script::default();
    let mut vacation_seen = false;
    for command in commands {
        match (command.name.as_str(), &command.marker) {
            ("require", None) => {}
            ("if", Some(Marker::Rule(_))) => {
                script.rules.push(rule(command, account.trash, naming)?)
            }
            ("if", Some(Marker::Vacation)) => {
                if vacation_seen {
                    return None;
                }
                vacation_seen = true;
                script.vacation = vacation(command, account)?;
            }
            _ => return None,
        }
    }
    Some(script)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Tag(String),
    Number(u64),
    Text(String),
    Punctuation(char),
    /// `# rule "<name>"`, with the JSON string.
    Rule(String),
    /// `# vacation`.
    Vacation,
}

/// The tokens of `source`, which is only ever as much Sieve as this module
/// writes: no `text:` strings, no bracket comments other than skipped ones.
fn tokens(source: &str) -> Option<Vec<Token>> {
    let mut chars = source.chars().peekable();
    let mut tokens = Vec::new();
    while let Some(&ch) = chars.peek() {
        match ch {
            ch if ch.is_whitespace() => {
                chars.next();
            }
            '#' => {
                chars.next();
                let mut line = String::new();
                while let Some(next) = chars.next_if(|next| *next != '\n') {
                    line.push(next);
                }
                let line = line.trim();
                if let Some(name) = line.strip_prefix("rule ") {
                    tokens.push(Token::Rule(name.trim().to_owned()));
                } else if line == "vacation" {
                    tokens.push(Token::Vacation);
                }
            }
            '/' => {
                chars.next();
                if chars.next()? != '*' {
                    return None;
                }
                loop {
                    if chars.next()? == '*' && chars.next_if_eq(&'/').is_some() {
                        break;
                    }
                }
            }
            '"' => {
                chars.next();
                let mut text = String::new();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => text.push(chars.next()?),
                        next => text.push(next),
                    }
                }
                tokens.push(Token::Text(text));
            }
            ':' => {
                chars.next();
                let word = word(&mut chars);
                if word.is_empty() {
                    return None;
                }
                tokens.push(Token::Tag(word.to_ascii_lowercase()));
            }
            '0'..='9' => {
                let mut digits = String::new();
                while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                    digits.push(digit);
                }
                let unit: u64 = match chars.peek() {
                    Some('K' | 'k') => 1 << 10,
                    Some('M' | 'm') => 1 << 20,
                    Some('G' | 'g') => 1 << 30,
                    _ => 1,
                };
                if unit != 1 {
                    chars.next();
                }
                tokens.push(Token::Number(
                    digits.parse::<u64>().ok()?.checked_mul(unit)?,
                ));
            }
            '{' | '}' | '(' | ')' | ',' | ';' | '[' | ']' => {
                chars.next();
                tokens.push(Token::Punctuation(ch));
            }
            ch if ch.is_ascii_alphabetic() || ch == '_' => {
                tokens.push(Token::Word(word(&mut chars).to_ascii_lowercase()));
            }
            _ => return None,
        }
    }
    Some(tokens)
}

fn word(chars: &mut Peekable<std::str::Chars<'_>>) -> String {
    let mut word = String::new();
    while let Some(next) = chars.next_if(|next| next.is_ascii_alphanumeric() || *next == '_') {
        word.push(next);
    }
    word
}

#[derive(Debug)]
enum Arg {
    Tag(String),
    Number(u64),
    Strings(Vec<String>),
}

#[derive(Debug)]
struct Test {
    name: String,
    args: Vec<Arg>,
    tests: Vec<Test>,
}

impl Test {
    /// A bare `true` or `false`.
    fn is_literal(&self, name: &str) -> bool {
        self.name == name && self.args.is_empty() && self.tests.is_empty()
    }
}

#[derive(Debug)]
enum Marker {
    Rule(String),
    Vacation,
}

#[derive(Debug)]
struct Command {
    marker: Option<Marker>,
    name: String,
    args: Vec<Arg>,
    test: Option<Test>,
    block: Option<Vec<Command>>,
}

struct Parser {
    tokens: Peekable<IntoIter<Token>>,
}

impl Parser {
    /// Commands up to the end of the script (`nested` false) or of a block
    /// (`nested` true, whose closing brace is consumed).
    fn commands(&mut self, nested: bool) -> Option<Vec<Command>> {
        let mut commands = Vec::new();
        let mut marker = None;
        loop {
            match self.tokens.next() {
                None => return (!nested && marker.is_none()).then_some(commands),
                Some(Token::Punctuation('}')) if nested && marker.is_none() => {
                    return Some(commands);
                }
                Some(Token::Rule(name)) if !nested && marker.is_none() => {
                    marker = Some(Marker::Rule(name));
                }
                Some(Token::Vacation) if !nested && marker.is_none() => {
                    marker = Some(Marker::Vacation);
                }
                Some(Token::Word(name)) => {
                    let args = self.args()?;
                    let test = match self.tokens.peek() {
                        Some(Token::Word(_)) => Some(self.test()?),
                        _ => None,
                    };
                    let block = match self.tokens.next()? {
                        Token::Punctuation(';') => None,
                        Token::Punctuation('{') => Some(self.commands(true)?),
                        _ => return None,
                    };
                    commands.push(Command {
                        marker: marker.take(),
                        name,
                        args,
                        test,
                        block,
                    });
                }
                Some(_) => return None,
            }
        }
    }

    fn test(&mut self) -> Option<Test> {
        let Some(Token::Word(name)) = self.tokens.next() else {
            return None;
        };
        let args = self.args()?;
        let tests = match self.tokens.peek() {
            Some(Token::Word(_)) => vec![self.test()?],
            Some(Token::Punctuation('(')) => {
                self.tokens.next();
                let mut tests = vec![self.test()?];
                loop {
                    match self.tokens.next()? {
                        Token::Punctuation(',') => tests.push(self.test()?),
                        Token::Punctuation(')') => break,
                        _ => return None,
                    }
                }
                tests
            }
            _ => Vec::new(),
        };
        Some(Test { name, args, tests })
    }

    fn args(&mut self) -> Option<Vec<Arg>> {
        let mut args = Vec::new();
        loop {
            match self.tokens.peek() {
                Some(Token::Tag(_)) => {
                    let Some(Token::Tag(tag)) = self.tokens.next() else {
                        return None;
                    };
                    args.push(Arg::Tag(tag));
                }
                Some(Token::Number(_)) => {
                    let Some(Token::Number(number)) = self.tokens.next() else {
                        return None;
                    };
                    args.push(Arg::Number(number));
                }
                Some(Token::Text(_)) => {
                    let Some(Token::Text(text)) = self.tokens.next() else {
                        return None;
                    };
                    args.push(Arg::Strings(vec![text]));
                }
                Some(Token::Punctuation('[')) => {
                    self.tokens.next();
                    let mut strings = Vec::new();
                    loop {
                        let Some(Token::Text(text)) = self.tokens.next() else {
                            return None;
                        };
                        strings.push(text);
                        match self.tokens.next()? {
                            Token::Punctuation(',') => {}
                            Token::Punctuation(']') => break,
                            _ => return None,
                        }
                    }
                    args.push(Arg::Strings(strings));
                }
                _ => return Some(args),
            }
        }
    }
}

/// The arguments of a command or test, sorted out.
#[derive(Default)]
struct Parts {
    contains: bool,
    is: bool,
    over: bool,
    under: bool,
    copy: bool,
    create: bool,
    mime: bool,
    anychild: bool,
    text: bool,
    /// Tags that take a value: `:comparator`, `:zone`, `:value`, `:days`,
    /// `:subject`, `:addresses`, `:from`, `:handle`, `:mailboxid`.
    named: BTreeMap<String, Arg>,
    positional: Vec<Arg>,
}

impl Parts {
    fn of(args: Vec<Arg>) -> Option<Self> {
        let mut parts = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let Arg::Tag(tag) = arg else {
                parts.positional.push(arg);
                continue;
            };
            match tag.as_str() {
                "contains" => parts.contains = true,
                "is" => parts.is = true,
                "over" => parts.over = true,
                "under" => parts.under = true,
                "copy" => parts.copy = true,
                "mime" => parts.mime = true,
                "anychild" => parts.anychild = true,
                "text" => parts.text = true,
                "create" => parts.create = true,
                "comparator" | "zone" | "value" | "days" | "subject" | "addresses" | "from"
                | "handle" | "mailboxid" => {
                    if parts.named.insert(tag, args.next()?).is_some() {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        Some(parts)
    }

    fn how(&self) -> Option<MatchKind> {
        match (self.contains, self.is) {
            (true, false) => Some(MatchKind::Contains),
            (false, true) => Some(MatchKind::Is),
            _ => None,
        }
    }

    /// The one string a named tag has, if any.
    fn string(&self, name: &str) -> Option<&str> {
        match self.named.get(name)? {
            Arg::Strings(strings) => match strings.as_slice() {
                [string] => Some(string),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the comparator is one of those FluxMail writes.
    fn comparator_is_ours(&self) -> bool {
        match self.named.get("comparator") {
            None => true,
            Some(_) => self
                .string("comparator")
                .is_some_and(|name| name == UNICODE_CASEMAP || name == "i;ascii-casemap"),
        }
    }

    /// The positional strings, as lists.
    fn lists(&self) -> Option<Vec<&[String]>> {
        self.positional
            .iter()
            .map(|arg| match arg {
                Arg::Strings(strings) => Some(strings.as_slice()),
                _ => None,
            })
            .collect()
    }
}

fn rule(command: Command, trash: Option<&str>, naming: Naming) -> Option<ServerRule> {
    let Some(Marker::Rule(json)) = &command.marker else {
        return None;
    };
    let name: String = serde_json::from_str(json).ok()?;
    if !command.args.is_empty() {
        return None;
    }
    let (enabled, test) = unwrap_disabled(command.test?)?;
    let (all, conditions) = if test.is_literal("true") {
        (true, Vec::new())
    } else if test.name == "allof" || test.name == "anyof" {
        if !test.args.is_empty() {
            return None;
        }
        let all = test.name == "allof";
        let conditions = test
            .tests
            .into_iter()
            .map(condition)
            .collect::<Option<Vec<_>>>()?;
        (all, conditions)
    } else {
        return None;
    };

    let mut actions = Vec::new();
    let mut stop = false;
    for action in command.block? {
        if stop || action.marker.is_some() || action.test.is_some() || action.block.is_some() {
            return None;
        }
        match action.name.as_str() {
            "stop" if action.args.is_empty() => stop = true,
            "fileinto" => {
                let parts = Parts::of(action.args)?;
                let [folder] = *parts.lists()?.as_slice() else {
                    return None;
                };
                let [folder] = folder else {
                    return None;
                };
                // By id, the folder is what `:mailboxid` names; the name
                // that follows is only what a server without that id uses.
                let folder = match (naming, parts.named.contains_key("mailboxid")) {
                    (Naming::Name, false) => folder.as_str(),
                    (Naming::MailboxId, true) => parts.string("mailboxid")?,
                    _ => return None,
                };
                actions.push(if parts.copy {
                    RuleAction::CopyTo(folder.to_owned())
                } else if trash == Some(folder) {
                    RuleAction::Delete
                } else {
                    RuleAction::MoveTo(folder.to_owned())
                });
            }
            "addflag" => {
                let parts = Parts::of(action.args)?;
                let [flag] = *parts.lists()?.as_slice() else {
                    return None;
                };
                let [flag] = flag else {
                    return None;
                };
                actions.push(if flag.eq_ignore_ascii_case(SEEN) {
                    RuleAction::MarkRead
                } else if flag.eq_ignore_ascii_case(FLAGGED) {
                    RuleAction::Flag
                } else {
                    RuleAction::AddKeyword(flag.clone())
                });
            }
            "redirect" => {
                let parts = Parts::of(action.args)?;
                if !parts.copy || parts.create {
                    return None;
                }
                let [address] = *parts.lists()?.as_slice() else {
                    return None;
                };
                let [address] = address else {
                    return None;
                };
                actions.push(RuleAction::Forward(EmailAddress::parse(address).ok()?));
            }
            _ => return None,
        }
    }
    Some(ServerRule {
        id: None,
        name,
        enabled,
        all,
        conditions,
        actions,
        stop,
    })
}

/// A disabled rule's or reply's test is `allof (false, <the test>)`: whether
/// it is enabled, and the test.
fn unwrap_disabled(mut test: Test) -> Option<(bool, Test)> {
    let disabled = test.name == "allof"
        && test.args.is_empty()
        && matches!(test.tests.as_slice(), [first, _] if first.is_literal("false"));
    if !disabled {
        return Some((true, test));
    }
    let inner = test.tests.pop()?;
    Some((false, inner))
}

fn condition(test: Test) -> Option<RuleCondition> {
    let (negated, test) = if test.name == "not" {
        if !test.args.is_empty() {
            return None;
        }
        let mut tests = test.tests;
        let inner = tests.pop()?;
        if !tests.is_empty() {
            return None;
        }
        (true, inner)
    } else {
        (false, test)
    };
    if !test.tests.is_empty() {
        return None;
    }
    let parts = Parts::of(test.args)?;
    if !parts.comparator_is_ours() {
        return None;
    }
    let text = |how: MatchKind, value: &str| TextMatch {
        how,
        value: value.to_owned(),
        negated,
    };
    match test.name.as_str() {
        "header" if parts.mime => {
            let lists = parts.lists()?;
            let ok = !negated
                && parts.anychild
                && parts.how() == Some(MatchKind::Contains)
                && lists.as_slice()
                    == [
                        ["content-disposition".to_owned()].as_slice(),
                        ["attachment".to_owned()].as_slice(),
                    ];
            ok.then_some(RuleCondition::HasAttachment)
        }
        "header" => {
            let how = parts.how()?;
            let [names, keys] = *parts.lists()?.as_slice() else {
                return None;
            };
            let [key] = keys else {
                return None;
            };
            match names {
                [name] => {
                    if !negated
                        && how == MatchKind::Contains
                        && name.eq_ignore_ascii_case("content-type")
                        && key == "multipart/mixed"
                    {
                        Some(RuleCondition::HasAttachment)
                    } else if name.eq_ignore_ascii_case("subject") {
                        Some(RuleCondition::Subject(text(how, key)))
                    } else if name.eq_ignore_ascii_case("from") && how == MatchKind::Contains {
                        Some(RuleCondition::From(text(how, key)))
                    } else {
                        Some(RuleCondition::Header {
                            name: name.clone(),
                            value: text(how, key),
                        })
                    }
                }
                [first, second]
                    if how == MatchKind::Contains
                        && first.eq_ignore_ascii_case("to")
                        && second.eq_ignore_ascii_case("cc") =>
                {
                    Some(RuleCondition::To(text(how, key)))
                }
                _ => None,
            }
        }
        "address" => {
            let how = parts.how()?;
            let [names, keys] = *parts.lists()?.as_slice() else {
                return None;
            };
            let [key] = keys else {
                return None;
            };
            match names {
                [name] if name.eq_ignore_ascii_case("from") => {
                    Some(RuleCondition::From(text(how, key)))
                }
                [first, second]
                    if first.eq_ignore_ascii_case("to") && second.eq_ignore_ascii_case("cc") =>
                {
                    Some(RuleCondition::To(text(how, key)))
                }
                _ => None,
            }
        }
        "body" if parts.text => {
            let how = parts.how()?;
            let [[key]] = *parts.lists()?.as_slice() else {
                return None;
            };
            Some(RuleCondition::Body(text(how, key)))
        }
        "size" if !negated => {
            let [Arg::Number(size)] = parts.positional.as_slice() else {
                return None;
            };
            match (parts.over, parts.under) {
                (true, false) => Some(RuleCondition::LargerThan(*size)),
                (false, true) => Some(RuleCondition::SmallerThan(*size)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn vacation(command: Command, account: &Account<'_>) -> Option<Vacation> {
    if !command.args.is_empty() {
        return None;
    }
    let (enabled, test) = unwrap_disabled(command.test?)?;
    let tests = if test.is_literal("true") {
        Vec::new()
    } else if test.name == "allof" && test.args.is_empty() {
        test.tests
    } else {
        return None;
    };
    let (mut from, mut until) = (None, None);
    for test in tests {
        if test.name != "currentdate" || !test.tests.is_empty() {
            return None;
        }
        let parts = Parts::of(test.args)?;
        if parts.string("zone") != Some("+0000") {
            return None;
        }
        let [[kind], [stamp]] = *parts.lists()?.as_slice() else {
            return None;
        };
        if kind != "iso8601" {
            return None;
        }
        let seconds = parse_iso8601_utc(stamp)?;
        let bound = match parts.string("value")? {
            "ge" => &mut from,
            "lt" => &mut until,
            _ => return None,
        };
        if bound.replace(seconds).is_some() {
            return None;
        }
    }

    let [reply] = <[Command; 1]>::try_from(command.block?).ok()?;
    if reply.name != "vacation"
        || reply.marker.is_some()
        || reply.test.is_some()
        || reply.block.is_some()
    {
        return None;
    }
    let parts = Parts::of(reply.args)?;
    let days = match parts.named.get("days") {
        Some(Arg::Number(days)) => u32::try_from(*days).ok().filter(|days| *days >= 1)?,
        _ => return None,
    };
    let days = (days != DEFAULT_DAYS).then_some(days);
    // The addresses are written again from the account's identities at
    // every save: whatever list is there reads back the same.
    if parts
        .named
        .get("addresses")
        .is_some_and(|addresses| !matches!(addresses, Arg::Strings(_)))
    {
        return None;
    }
    if parts.named.contains_key("handle") && parts.string("handle") != Some(HANDLE) {
        return None;
    }
    // A sender address that is no identity's (any more) reads as none.
    let identity = match parts.named.get("from") {
        None => None,
        Some(_) => {
            let from = parts.string("from")?;
            account
                .identities
                .iter()
                .find(|(_, address)| address.eq_ignore_ascii_case(from))
                .map(|(id, _)| *id)
        }
    };
    let subject = match parts.named.get("subject") {
        None => None,
        Some(_) => Some(parts.string("subject")?.to_owned()),
    };
    let [[reason]] = *parts.lists()?.as_slice() else {
        return None;
    };
    let (text, html) = if parts.mime {
        let (text, html) = split_alternative(reason)?;
        (text, Some(html))
    } else {
        (reason.clone(), None)
    };
    Some(Vacation {
        enabled,
        subject,
        text,
        html,
        from,
        until,
        days,
        identity,
    })
}

#[cfg(test)]
mod tests;
