//! The Sieve script FluxMail keeps on an account's ManageSieve server for
//! its filter rules and its automatic reply, and the way back from the
//! script to them.
//!
//! The script is written to be read back by [`parse`] into the rules it was
//! made from. [`parse`] reads other Sieve too, as far as it says something
//! rules can say (see the `read` module): the layout below is what
//! [`generate`] writes. A script with anything else in it has no reading and
//! is never replaced.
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
//! * A server's Sieve takes folder names in UTF-8 or, by a setting it does
//!   not advertise (Cyrus `sieve_utf8fileinto`), in IMAP's modified UTF-7.
//!   Where the two differ and the server has `mailbox`, `fileinto` picks at
//!   run time: the modified UTF-7 name when only that one is a folder (`if
//!   allof (not mailboxexists "<name>", mailboxexists "<utf-7>")`), else the
//!   UTF-8 one. Both read back as the folder of the UTF-8 name.
//! * Line breaks in text read back as `\n`.
//! * Where the server names folders by id (JMAP), a `fileinto` is `fileinto
//!   :mailboxid "<id>" "<id>"` (RFC 9042, [`Naming::MailboxId`]) and the script
//!   requires `mailboxid`; the id, not a name, is what a rule reads back as
//!   its folder. A script names its folders one way only.
//! * `MatchKind::Matches` is `:matches` (`*` any run of characters, `?` any
//!   one) and `MatchKind::Regex` is `:regex` (the `regex` extension, with the
//!   default comparator, which folds ASCII letters only). A `From` or `To` that
//!   matches by one of them tests the address alone, as `address :is` does.
//! * `EnvelopeFrom` and `EnvelopeTo` are `envelope "from"` and `envelope "to"`
//!   (the `envelope` extension). `SpamScore` and `Virus` are `spamtest` and
//!   `virustest` with `:value "ge"` and the numeric comparator (RFC 5235; a
//!   virus is a score of 2 and up). `Duplicate` is `duplicate` with
//!   `:header` and `:seconds` (RFC 7352).
//! * `Discard` is `discard`, `Redirect` is `redirect` without `:copy`,
//!   `Reject` and `Ereject` are `reject` and `ereject` (RFC 5429), which a
//!   rule cannot combine with an action that files, forwards or drops the
//!   message. `AddHeader` and `DeleteHeader` are `addheader` and
//!   `deleteheader` (the `editheader` extension). `Notify` is `notify
//!   :message "..." "mailto:<address>"`, where the server's `enotify` lists
//!   `mailto`.
//! * The reply waits [`Vacation::seconds`] with `:seconds` (the
//!   `vacation-seconds` extension) in place of `:days`, and files a copy of
//!   what it sends in [`Vacation::fcc`] with `:fcc` (the `fcc` extension,
//!   folders named by name only).

use std::collections::BTreeSet;

use fluxmail_proto::{
    IdentityId, MailboxId, MatchKind, RuleAction, RuleCondition, TextMatch, Vacation,
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use crate::calendar::iso8601_utc;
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
/// The comparator `spamtest` and `virustest` compare their scores with, and
/// the extension that names it.
const NUMERIC_COMPARATOR: &str = "i;ascii-numeric";
const NUMERIC_EXTENSION: &str = "comparator-i;ascii-numeric";
/// The `virustest` score from which a virus was found, cured or suspected
/// (RFC 5235 section 3).
const VIRUS_FOUND: u32 = 2;
/// How many days a `vacation` without `:days` waits before it answers the
/// same sender again (RFC 5230 section 4.1).
const RFC_DEFAULT_DAYS: u32 = 7;
/// What a `mailto:` address keeps as it is; the rest is percent-encoded.
const MAILTO: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'@')
    .remove(b'.')
    .remove(b'-')
    .remove(b'_')
    .remove(b'+');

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
    /// The account's folders, by [`MailboxId`] and as the script names them:
    /// the ones the automatic reply can file a copy in (`:fcc`). Empty where
    /// there are none to name.
    pub folders: &'a [(MailboxId, String)],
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
    /// where the server has it. A regular expression is matched with the
    /// default comparator, the one `:regex` is defined for.
    fn comparator(&mut self, how: MatchKind) -> String {
        if how != MatchKind::Regex && self.capabilities.supports(UNICODE_CASEMAP_EXTENSION) {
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

        let redirects = rule
            .actions
            .iter()
            .filter(|action| matches!(action, RuleAction::Forward(_) | RuleAction::Redirect(_)))
            .count();
        if let Some(most) = self.capabilities.max_redirects
            && redirects > usize::try_from(most).unwrap_or(usize::MAX)
        {
            return Err(Refusal::Unsupported(format!(
                "the server's Sieve lets a script forward a message {most} times at most, and {who} forwards it {redirects} times"
            )));
        }
        let refuses = rule
            .actions
            .iter()
            .any(|action| matches!(action, RuleAction::Reject(_) | RuleAction::Ereject(_)));
        let deciding = rule
            .actions
            .iter()
            .filter(|action| {
                matches!(
                    action,
                    RuleAction::MoveTo(_)
                        | RuleAction::CopyTo(_)
                        | RuleAction::Delete
                        | RuleAction::Forward(_)
                        | RuleAction::Redirect(_)
                        | RuleAction::Discard
                        | RuleAction::Reject(_)
                        | RuleAction::Ereject(_)
                )
            })
            .count();
        if refuses && deciding > 1 {
            return Err(Refusal::Invalid(format!(
                "{who} refuses a message and also files, forwards or drops it, which Sieve does not allow"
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
                RuleAction::ForwardAsAttachment(_) => {
                    return Err(Refusal::Unsupported(format!(
                        "Sieve cannot forward a message as an attachment, which {who} asks for"
                    )));
                }
                RuleAction::Redirect(address) => {
                    others.push(format!("redirect {};", quote(address.as_str())?));
                }
                RuleAction::Reject(reason) => {
                    self.need("reject", &who)?;
                    others.push(format!("reject {};", quote(reason)?));
                }
                RuleAction::Ereject(reason) => {
                    self.need("ereject", &who)?;
                    others.push(format!("ereject {};", quote(reason)?));
                }
                RuleAction::Discard => others.push("discard;".to_owned()),
                RuleAction::AddHeader { name, value, last } => {
                    self.need("editheader", &who)?;
                    header_name(name, &who)?;
                    let last = if *last { " :last" } else { "" };
                    others.push(format!(
                        "addheader{last} {} {};",
                        quote(name)?,
                        quote(value)?
                    ));
                }
                RuleAction::DeleteHeader { name, value } => {
                    self.need("editheader", &who)?;
                    header_name(name, &who)?;
                    others.push(match value {
                        None => format!("deleteheader {};", quote(name)?),
                        Some(text) => {
                            if text.negated {
                                return Err(Refusal::Invalid(format!(
                                    "a header field is deleted by a value it matches, never by one it does not (in {who})"
                                )));
                            }
                            self.match_type(text.how, &who)?;
                            let comparator = self.comparator(text.how);
                            format!(
                                "deleteheader{comparator} {} {} {};",
                                how(text.how),
                                quote(name)?,
                                quote(&text.value)?
                            )
                        }
                    });
                }
                RuleAction::Notify { to, message } => {
                    if !self.capabilities.notifies("mailto") {
                        return Err(Refusal::Unsupported(format!(
                            "the server's Sieve cannot notify by mailto, which {who} needs"
                        )));
                    }
                    self.extensions.insert("enotify");
                    let message = match message {
                        Some(message) => format!(" :message {}", quote(message)?),
                        None => String::new(),
                    };
                    let method = format!("mailto:{}", utf8_percent_encode(to.as_str(), MAILTO));
                    others.push(format!("notify{message} {};", quote(&method)?));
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
                let name = quote(folder)?;
                let plain = format!("fileinto{copy}{create} {name};");
                match super::utf7_name(folder).filter(|_| self.capabilities.tests_mailbox_names()) {
                    Some(utf7) => {
                        self.extensions.insert("mailbox");
                        let utf7 = quote(&utf7)?;
                        // Indented as the lines of a rule's block are.
                        format!(
                            "if allof (not mailboxexists {name}, mailboxexists {utf7}) {{\n        fileinto{copy} {utf7};\n    }} else {{\n        {plain}\n    }}"
                        )
                    }
                    None => plain,
                }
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
            RuleCondition::From(text) => self.address_test("\"from\"", text, who),
            RuleCondition::To(text) => self.address_test("[\"to\", \"cc\"]", text, who),
            RuleCondition::Subject(text) => self.text_test("header", "\"subject\"", text, who),
            RuleCondition::Header { name, value } => {
                header_name(name, who)?;
                self.text_test("header", &quote(name)?, value, who)
            }
            RuleCondition::EnvelopeFrom(text) => {
                self.need("envelope", who)?;
                self.text_test("envelope", "\"from\"", text, who)
            }
            RuleCondition::EnvelopeTo(text) => {
                self.need("envelope", who)?;
                self.text_test("envelope", "\"to\"", text, who)
            }
            RuleCondition::Body(text) => {
                self.need("body", who)?;
                self.match_type(text.how, who)?;
                let comparator = self.comparator(text.how);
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
            RuleCondition::SpamScore { at_least, negated } => {
                if !(1..=10).contains(at_least) {
                    return Err(Refusal::Invalid(format!(
                        "a spam score of {at_least} is not one from 1 to 10 (in {who})"
                    )));
                }
                self.scored("spamtest", u32::from(*at_least), *negated, who)
            }
            RuleCondition::Virus { negated } => {
                self.scored("virustest", VIRUS_FOUND, *negated, who)
            }
            RuleCondition::Duplicate {
                header,
                seconds,
                negated,
            } => {
                self.need("duplicate", who)?;
                let mut test = "duplicate".to_owned();
                if let Some(name) = header {
                    header_name(name, who)?;
                    test.push_str(&format!(" :header {}", quote(name)?));
                }
                if let Some(seconds) = seconds {
                    test.push_str(&format!(" :seconds {seconds}"));
                }
                Ok(negate(*negated, test))
            }
        }
    }

    /// `From` and `To`: what must be contained is looked for in the whole
    /// header (name and address), what must be matched in the address alone.
    fn address_test(
        &mut self,
        names: &str,
        text: &TextMatch,
        who: &str,
    ) -> Result<String, Refusal> {
        let test = match text.how {
            MatchKind::Contains => "header",
            _ => "address",
        };
        self.text_test(test, names, text, who)
    }

    /// `test` (`header`, `address` or `envelope`) of the header(s) or part
    /// `names` (already a Sieve string or string list) against `text`.
    fn text_test(
        &mut self,
        test: &str,
        names: &str,
        text: &TextMatch,
        who: &str,
    ) -> Result<String, Refusal> {
        self.match_type(text.how, who)?;
        let comparator = self.comparator(text.how);
        let how = how(text.how);
        let test = format!("{test}{comparator} {how} {names} {}", quote(&text.value)?);
        Ok(negate(text.negated, test))
    }

    /// Notes what a match type needs of the server: only `:regex` needs an
    /// extension.
    fn match_type(&mut self, how: MatchKind, who: &str) -> Result<(), Refusal> {
        if how == MatchKind::Regex {
            self.need("regex", who)
        } else {
            Ok(())
        }
    }

    /// A `spamtest` or `virustest` that holds from `score` up, or, `negated`,
    /// below it. Scores are compared as numbers.
    fn scored(
        &mut self,
        test: &'static str,
        score: u32,
        negated: bool,
        who: &str,
    ) -> Result<String, Refusal> {
        self.need(test, who)?;
        self.need("relational", who)?;
        self.need(NUMERIC_EXTENSION, who)?;
        Ok(negate(
            negated,
            format!("{test} :comparator \"{NUMERIC_COMPARATOR}\" :value \"ge\" \"{score}\""),
        ))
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
        let mut command = match vacation.seconds {
            Some(seconds) => {
                if vacation.days.is_some() || seconds == 0 {
                    return Err(Refusal::Invalid(
                        "the automatic reply waits a number of seconds or of days, not both, and not none"
                            .to_owned(),
                    ));
                }
                self.need("vacation-seconds", who)?;
                format!("vacation :seconds {seconds}")
            }
            None => format!("vacation :days {}", vacation.days.unwrap_or(DEFAULT_DAYS)),
        };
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
        if let Some(id) = vacation.fcc {
            if self.naming != Naming::Name {
                return Err(Refusal::Unsupported(
                    "the server names folders by id, and the automatic reply files its copy (:fcc) by a folder's name"
                        .to_owned(),
                ));
            }
            self.need("fcc", who)?;
            let (_, name) = self
                .account
                .folders
                .iter()
                .find(|(candidate, _)| *candidate == id)
                .ok_or_else(|| {
                    Refusal::Invalid(
                        "the automatic reply files its copy in a folder the account does not have"
                            .to_owned(),
                    )
                })?;
            command.push_str(&format!(" :fcc {}", quote(name)?));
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
        MatchKind::Matches => ":matches",
        MatchKind::Regex => ":regex",
    }
}

/// Whether `name` can name a header field in a script.
fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_graphic() && ch != ':' && ch != '"' && ch != '\\')
}

fn header_name(name: &str, who: &str) -> Result<(), Refusal> {
    if is_header_name(name) {
        Ok(())
    } else {
        Err(Refusal::Invalid(format!(
            "{name:?} is not a header name (in {who})"
        )))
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

mod read;
mod syntax;

/// What a script says: the rules and the automatic reply in it, whoever
/// wrote it. `None` for a script some part of which FluxMail's rules cannot
/// express (see [`read`]), which is left as it is. The account's trash
/// folder is the one a `fileinto` of which reads as `Delete`.
pub fn parse(content: &str, account: &Account<'_>) -> Option<Script> {
    parse_with(content, account, Naming::Name)
}

/// [`parse`] for a script that names folders as `naming` says (what
/// [`generate_with`] wrote). A `fileinto` that names its folder the other
/// way has no reading.
pub fn parse_with(content: &str, account: &Account<'_>, naming: Naming) -> Option<Script> {
    read::script(content, account, naming)
}

#[cfg(test)]
mod tests;
