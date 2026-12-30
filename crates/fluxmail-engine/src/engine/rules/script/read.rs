//! What a Sieve script says in FluxMail's terms: rules and an automatic
//! reply. The script is any Sieve (see [`super::syntax`]); `None` when
//! something in it has no meaning as a rule, so that a script FluxMail
//! cannot express is never rewritten into one it can.
//!
//! What reads as a rule:
//!
//! * An `if` is a rule; `# rule "<name>"` before it names the rule. Its test
//!   is `true`, one condition, or `allof`/`anyof` of conditions, with `not`
//!   in front of a condition that has a negated form or of a whole group
//!   (which turns `allof` into `anyof` and the other way round). A test with
//!   several keys is a group of conditions. A group in a group of the other
//!   kind has no reading.
//! * `allof (false, ...)` (also `if false`) is a rule that is off.
//! * An `if` whose block is one more `if` is both tests together.
//! * `elsif` and `else` read as rules after the `if`, which is right when
//!   every branch but the last ends in `stop`, so that a later one only runs
//!   where the earlier ones did not.
//! * Commands outside any `if` are a rule without conditions.
//! * `address :contains` has no reading: a `From` or `To` that must contain
//!   a text is about the whole header, names included, and written back it
//!   would match more mail than the script did.
//! * An `if` with nothing but one `vacation`, whose test is `true` or about
//!   `currentdate` in UTC, is the automatic reply (at most one, and before
//!   any rule that stops).
//! * A script that requires `variables` or `encoded-character` and has a
//!   string holding `${` has no reading: that string may not be what it says.
//!
//! Actions are `fileinto`, `addflag`, `redirect`, `reject`, `ereject`,
//! `discard`, `addheader`, `deleteheader` and `notify` by `mailto:`, and a
//! last `stop`. An `addflag` after a `fileinto` has no reading: written
//! back, it would come before and change what the `fileinto` files. The one
//! `if` with an `else` read inside a block is the choice between the two
//! names of a folder, as one `fileinto` of its UTF-8 name.

use std::collections::{BTreeMap, BTreeSet};

use fluxmail_proto::{EmailAddress, MatchKind, RuleAction, RuleCondition, TextMatch, Vacation};
use percent_encoding::percent_decode_str;

use super::syntax::{Arg, Command, Test, commands};
use super::{
    Account, DEFAULT_DAYS, FLAGGED, NUMERIC_COMPARATOR, Naming, RFC_DEFAULT_DAYS, SEEN, Script,
    UNICODE_CASEMAP, is_header_name, split_alternative,
};
use crate::ServerRule;
use crate::calendar::parse_iso8601_utc;

/// The match types of `header`, `address`, `envelope` and `body` tests.
const MATCH_TYPES: [&str; 4] = ["contains", "is", "matches", "regex"];

/// The script's rules and reply; `None` when it has none that FluxMail can
/// hold.
pub(super) fn script(content: &str, account: &Account<'_>, naming: Naming) -> Option<Script> {
    let mut reader = Reader {
        account,
        naming,
        script: Script::default(),
        vacation_seen: false,
        stopped: false,
    };
    let commands = commands(content)?;
    let substitutable = commands.iter().any(|command| command.holds("${"));
    let mut items = commands.into_iter().peekable();
    while let Some(command) = items.next() {
        match command.name.as_str() {
            "require" => {
                let [Arg::Strings(extensions)] = command.args.as_slice() else {
                    return None;
                };
                // These change what a quoted string says (`${1}`, RFC 5229;
                // `${hex: 40}`, RFC 5228 section 2.4.2.4): read and written
                // back without them it would be taken literally. A script
                // with no string holding `${` has no such string.
                if command.test.is_some()
                    || command.block.is_some()
                    || substitutable
                        && extensions.iter().any(|extension| {
                            extension.eq_ignore_ascii_case("variables")
                                || extension.eq_ignore_ascii_case("encoded-character")
                        })
                {
                    return None;
                }
            }
            "if" => {
                let mut branches = vec![command];
                while let Some(next) =
                    items.next_if(|next| matches!(next.name.as_str(), "elsif" | "else"))
                {
                    branches.push(next);
                }
                reader.branches(branches)?;
            }
            "elsif" | "else" => return None,
            _ => {
                let mut run = vec![command];
                while let Some(next) = items.next_if(|next| {
                    !matches!(next.name.as_str(), "require" | "if" | "elsif" | "else")
                }) {
                    run.push(next);
                }
                reader.run(run)?;
            }
        }
    }
    Some(reader.script)
}

struct Reader<'a> {
    account: &'a Account<'a>,
    naming: Naming,
    script: Script,
    vacation_seen: bool,
    /// A rule read so far ends the script for some messages.
    stopped: bool,
}

impl Reader<'_> {
    /// An `if` with its `elsif` and `else`.
    fn branches(&mut self, branches: Vec<Command>) -> Option<()> {
        let count = branches.len();
        let mut rules = Vec::with_capacity(count);
        for (index, branch) in branches.into_iter().enumerate() {
            let last = index + 1 == count;
            let expected = match index {
                0 => "if",
                _ if last && branch.test.is_none() => "else",
                _ => "elsif",
            };
            if branch.name != expected || !branch.args.is_empty() {
                return None;
            }
            if (branch.name == "else") == branch.test.is_some() {
                return None;
            }
            let block = branch.block?;
            if !last && block.last().is_none_or(|command| !is_stop(command)) {
                return None;
            }
            rules.push((branch.rule, branch.test, block));
        }
        if let [(None, test, block)] = rules.as_mut_slice()
            && let [only] = block.as_slice()
            && only.name == "vacation"
        {
            let test = test.take()?;
            let reply = rules.pop()?.2.pop()?;
            return self.vacation(Some(test), reply);
        }
        for (name, test, block) in rules {
            self.rule(name.unwrap_or_default(), test, block)?;
        }
        Some(())
    }

    /// Commands outside any `if`: a rule that applies to every message, or
    /// the automatic reply when that is all there is.
    fn run(&mut self, mut run: Vec<Command>) -> Option<()> {
        match run.as_slice() {
            [only] if only.name == "vacation" => {
                let reply = run.pop()?;
                self.vacation(None, reply)
            }
            _ => self.rule(String::new(), None, run),
        }
    }

    fn rule(&mut self, name: String, test: Option<Test>, block: Vec<Command>) -> Option<()> {
        let (mut enabled, mut group) = match test {
            None => (true, Group::always()),
            Some(test) => {
                let (enabled, test) = unwrap_disabled(test);
                (enabled, group(test, false)?)
            }
        };
        let mut block = block;
        // A block that is one more `if` adds its test to this one.
        while block.len() == 1 && block.first().is_some_and(|command| command.name == "if") {
            let nested = block.pop()?;
            if !nested.args.is_empty() {
                return None;
            }
            let (nested_enabled, test) = unwrap_disabled(nested.test?);
            enabled &= nested_enabled;
            group = group.and(self::group(test, false)?)?;
            block = nested.block?;
        }
        let (actions, stop) = self.actions(block)?;
        self.stopped |= stop;
        self.script.rules.push(ServerRule {
            id: None,
            name,
            enabled,
            all: group.all,
            conditions: group.conditions,
            actions,
            stop,
        });
        Some(())
    }

    fn actions(&self, block: Vec<Command>) -> Option<(Vec<RuleAction<String>>, bool)> {
        let mut actions = Vec::new();
        let mut stop = false;
        // A flag set after a `fileinto` does not reach the message filed.
        let mut filed = false;
        let mut block = block.into_iter();
        while let Some(mut action) = block.next() {
            if action.name == "if" {
                action = either_name(action, block.next()?)?;
            }
            if stop || action.test.is_some() || action.block.is_some() {
                return None;
            }
            let args = action.args;
            match action.name.as_str() {
                "stop" if args.is_empty() => stop = true,
                "fileinto" => {
                    let parts = Parts::of(args)?;
                    parts.only(&["copy", "create"], &["mailboxid"])?;
                    let [folder] = *parts.lists()?.as_slice() else {
                        return None;
                    };
                    let [folder] = folder else {
                        return None;
                    };
                    // By id, the folder is what `:mailboxid` names; the name
                    // that follows is only what a server without that id uses.
                    let folder = match (self.naming, parts.named.contains_key("mailboxid")) {
                        (Naming::Name, false) => folder.as_str(),
                        (Naming::MailboxId, true) => parts.string("mailboxid")?,
                        _ => return None,
                    };
                    filed = true;
                    actions.push(if parts.has("copy") {
                        RuleAction::CopyTo(folder.to_owned())
                    } else if self.account.trash == Some(folder) {
                        RuleAction::Delete
                    } else {
                        RuleAction::MoveTo(folder.to_owned())
                    });
                }
                "addflag" => {
                    let parts = Parts::of(args)?;
                    parts.only(&[], &[])?;
                    let [flag] = *parts.lists()?.as_slice() else {
                        return None;
                    };
                    let [flag] = flag else {
                        return None;
                    };
                    if filed {
                        return None;
                    }
                    actions.push(if flag.eq_ignore_ascii_case(SEEN) {
                        RuleAction::MarkRead
                    } else if flag.eq_ignore_ascii_case(FLAGGED) {
                        RuleAction::Flag
                    } else {
                        RuleAction::AddKeyword(flag.clone())
                    });
                }
                "redirect" => {
                    let parts = Parts::of(args)?;
                    parts.only(&["copy"], &[])?;
                    let address = EmailAddress::parse(parts.one_string()?).ok()?;
                    actions.push(if parts.has("copy") {
                        RuleAction::Forward(address)
                    } else {
                        RuleAction::Redirect(address)
                    });
                }
                "reject" | "ereject" => {
                    let parts = Parts::of(args)?;
                    parts.only(&[], &[])?;
                    let reason = parts.one_string()?.to_owned();
                    actions.push(if action.name == "reject" {
                        RuleAction::Reject(reason)
                    } else {
                        RuleAction::Ereject(reason)
                    });
                }
                "discard" if args.is_empty() => actions.push(RuleAction::Discard),
                "addheader" => {
                    let parts = Parts::of(args)?;
                    parts.only(&["last"], &[])?;
                    let [[name], [value]] = *parts.lists()?.as_slice() else {
                        return None;
                    };
                    if !is_header_name(name) {
                        return None;
                    }
                    actions.push(RuleAction::AddHeader {
                        name: name.clone(),
                        value: value.clone(),
                        last: parts.has("last"),
                    });
                }
                "deleteheader" => {
                    let parts = Parts::of(args)?;
                    parts.only(&MATCH_TYPES, &["comparator"])?;
                    if !parts.comparator_is_ours() {
                        return None;
                    }
                    let (name, value) = match *parts.lists()?.as_slice() {
                        [[name]] => (name, None),
                        [[name], [value]] => (name, Some(value)),
                        _ => return None,
                    };
                    if !is_header_name(name) {
                        return None;
                    }
                    let value = match value {
                        None if MATCH_TYPES.iter().any(|kind| parts.has(kind)) => return None,
                        None => None,
                        Some(value) => Some(TextMatch {
                            how: parts.how()?,
                            value: value.clone(),
                            negated: false,
                        }),
                    };
                    actions.push(RuleAction::DeleteHeader {
                        name: name.clone(),
                        value,
                    });
                }
                "notify" => {
                    let parts = Parts::of(args)?;
                    parts.only(&[], &["message"])?;
                    let method = parts.one_string()?;
                    let scheme = method.get(..7)?;
                    if !scheme.eq_ignore_ascii_case("mailto:") {
                        return None;
                    }
                    let address = method.get(7..)?;
                    if address.contains('?') {
                        return None;
                    }
                    let address = percent_decode_str(address).decode_utf8().ok()?;
                    let message = match parts.named.get("message") {
                        None => None,
                        Some(_) => Some(parts.string("message")?.to_owned()),
                    };
                    actions.push(RuleAction::Notify {
                        to: EmailAddress::parse(&address).ok()?,
                        message,
                    });
                }
                _ => return None,
            }
        }
        Some((actions, stop))
    }

    /// The automatic reply: `reply` is its `vacation` command, `test` what
    /// the `if` around it tests.
    fn vacation(&mut self, test: Option<Test>, reply: Command) -> Option<()> {
        if self.vacation_seen || self.stopped {
            return None;
        }
        self.vacation_seen = true;
        let (enabled, tests) = match test {
            None => (true, Vec::new()),
            Some(test) => {
                let (enabled, test) = unwrap_disabled(test);
                let tests = if test.is_literal("true") {
                    Vec::new()
                } else if test.name == "allof" && test.args.is_empty() {
                    test.tests
                } else {
                    vec![test]
                };
                (enabled, tests)
            }
        };
        let (mut from, mut until) = (None, None);
        for test in tests {
            if test.name != "currentdate" || !test.tests.is_empty() {
                return None;
            }
            let parts = Parts::of(test.args)?;
            parts.only(&[], &["zone", "value"])?;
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

        if !reply.args.iter().any(|arg| matches!(arg, Arg::Strings(_)))
            || reply.test.is_some()
            || reply.block.is_some()
        {
            return None;
        }
        let parts = Parts::of(reply.args)?;
        parts.only(
            &["mime"],
            &[
                "days",
                "seconds",
                "subject",
                "addresses",
                "from",
                "handle",
                "fcc",
            ],
        )?;
        let (days, seconds) = match (parts.named.get("days"), parts.named.get("seconds")) {
            (None, None) => (Some(RFC_DEFAULT_DAYS), None),
            (Some(Arg::Number(days)), None) => {
                let days = u32::try_from(*days).ok().filter(|days| *days >= 1)?;
                ((days != DEFAULT_DAYS).then_some(days), None)
            }
            (None, Some(Arg::Number(seconds))) => (
                None,
                Some(
                    u32::try_from(*seconds)
                        .ok()
                        .filter(|seconds| *seconds >= 1)?,
                ),
            ),
            _ => return None,
        };
        // The addresses and the handle are written again at every save, from
        // the account's identities and as FluxMail's own: whatever is there
        // reads back the same.
        for tag in ["addresses", "handle"] {
            if parts
                .named
                .get(tag)
                .is_some_and(|value| !matches!(value, Arg::Strings(_)))
            {
                return None;
            }
        }
        // A sender address that is no identity's (any more) reads as none.
        let identity = match parts.named.get("from") {
            None => None,
            Some(_) => {
                let from = parts.string("from")?;
                self.account
                    .identities
                    .iter()
                    .find(|(_, address)| address.eq_ignore_ascii_case(from))
                    .map(|(id, _)| *id)
            }
        };
        let fcc = match parts.named.get("fcc") {
            None => None,
            Some(_) => {
                if self.naming != Naming::Name {
                    return None;
                }
                let folder = parts.string("fcc")?;
                let (id, _) = self
                    .account
                    .folders
                    .iter()
                    .find(|(_, name)| name == folder)?;
                Some(*id)
            }
        };
        let subject = match parts.named.get("subject") {
            None => None,
            Some(_) => Some(parts.string("subject")?.to_owned()),
        };
        let [[reason]] = *parts.lists()?.as_slice() else {
            return None;
        };
        let (text, html) = if parts.has("mime") {
            let (text, html) = split_alternative(reason)?;
            (text, Some(html))
        } else {
            (reason.clone(), None)
        };
        self.script.vacation = Vacation {
            enabled,
            subject,
            text,
            html,
            from,
            until,
            days,
            identity,
            seconds,
            fcc,
        };
        Some(())
    }
}

fn is_stop(command: &Command) -> bool {
    command.name == "stop" && command.args.is_empty()
}

/// The `fileinto` that stands for an `if` and its `else` filing in one folder
/// by whichever of its two names the server knows: the one with the UTF-8
/// name. `None` for any other choice.
fn either_name(choice: Command, otherwise: Command) -> Option<Command> {
    let bare_else =
        otherwise.name == "else" && otherwise.args.is_empty() && otherwise.test.is_none();
    if !choice.args.is_empty() || !bare_else {
        return None;
    }
    let test = choice.test?;
    let [by_utf7] = <[Command; 1]>::try_from(choice.block?).ok()?;
    let [by_name] = <[Command; 1]>::try_from(otherwise.block?).ok()?;
    let (copy, name) = filing(&by_name)?;
    let (utf7_copy, utf7) = filing(&by_utf7)?;
    if copy != utf7_copy
        || super::super::utf7_name(name).as_deref() != Some(utf7)
        || test.name != "allof"
        || !test.args.is_empty()
    {
        return None;
    }
    let [missing, present] = test.tests.as_slice() else {
        return None;
    };
    if missing.name != "not" || !missing.args.is_empty() {
        return None;
    }
    let [missing] = missing.tests.as_slice() else {
        return None;
    };
    (asks_for(missing, name) && asks_for(present, utf7)).then_some(by_name)
}

/// Whether a `fileinto` by name keeps the message too, and the folder.
fn filing(command: &Command) -> Option<(bool, &str)> {
    if command.name != "fileinto" || command.test.is_some() || command.block.is_some() {
        return None;
    }
    let (Arg::Strings(folders), tags) = command.args.split_last()? else {
        return None;
    };
    let [folder] = folders.as_slice() else {
        return None;
    };
    let mut copy = false;
    for tag in tags {
        match tag {
            Arg::Tag(tag) if tag == "copy" => copy = true,
            Arg::Tag(tag) if tag == "create" => {}
            _ => return None,
        }
    }
    Some((copy, folder))
}

/// Whether `test` is `mailboxexists` of `folder`.
fn asks_for(test: &Test, folder: &str) -> bool {
    test.name == "mailboxexists"
        && test.tests.is_empty()
        && matches!(test.args.as_slice(), [Arg::Strings(names)] if *names == [folder])
}

/// Conditions that hold together (`all`) or one of which holds.
struct Group {
    all: bool,
    conditions: Vec<RuleCondition>,
}

impl Group {
    /// No condition: every message.
    fn always() -> Self {
        Self {
            all: true,
            conditions: Vec::new(),
        }
    }

    /// `conditions` of which one holds, or, `all`, every one.
    fn of(conditions: Vec<RuleCondition>, all: bool) -> Self {
        Self {
            all: all || conditions.len() <= 1,
            conditions,
        }
    }

    fn one(condition: RuleCondition) -> Self {
        Self::of(vec![condition], true)
    }

    /// Both groups holding; `None` when one of them is a choice between
    /// several conditions.
    fn and(mut self, other: Self) -> Option<Self> {
        if !self.all || !other.all {
            return None;
        }
        self.conditions.extend(other.conditions);
        Some(self)
    }
}

/// A disabled rule's or reply's test is `allof (false, <the test>)`, or
/// `false`: whether it is enabled, and the test that is left.
fn unwrap_disabled(mut test: Test) -> (bool, Test) {
    if test.is_literal("false") {
        return (false, Test::literal("true"));
    }
    if test.name != "allof" || !test.args.is_empty() {
        return (true, test);
    }
    let before = test.tests.len();
    test.tests.retain(|inner| !inner.is_literal("false"));
    if test.tests.len() == before {
        return (true, test);
    }
    let test = match test.tests.len() {
        0 => Test::literal("true"),
        1 => test.tests.pop().unwrap_or_else(|| Test::literal("true")),
        _ => test,
    };
    (false, test)
}

/// The conditions a test makes, with its truth turned around when `negate`.
fn group(test: Test, negate: bool) -> Option<Group> {
    match test.name.as_str() {
        "not" => {
            if !test.args.is_empty() {
                return None;
            }
            let [inner] = <[Test; 1]>::try_from(test.tests).ok()?;
            group(inner, !negate)
        }
        "allof" | "anyof" => {
            if !test.args.is_empty() {
                return None;
            }
            let all = (test.name == "allof") != negate;
            let mut conditions = Vec::new();
            for member in test.tests {
                if member.is_literal("true") || member.is_literal("false") {
                    // The one that changes nothing is left out; the other
                    // settles the group, which no condition says.
                    if (member.is_literal("true") != negate) == all {
                        continue;
                    }
                    return None;
                }
                let inner = group(member, negate)?;
                // A member that always holds (`not false`, `allof (true)`)
                // settles a choice, and left out it would narrow it.
                if inner.conditions.len() > 1 && inner.all != all
                    || !all && inner.conditions.is_empty()
                {
                    return None;
                }
                conditions.extend(inner.conditions);
            }
            // A choice with nothing left to choose from (`anyof (false)`)
            // never holds, while no conditions would mean always.
            (all || !conditions.is_empty()).then(|| Group::of(conditions, all))
        }
        "true" if !negate && test.is_literal("true") => Some(Group::always()),
        "false" if negate && test.is_literal("false") => Some(Group::always()),
        _ => condition(test, negate),
    }
}

/// The condition(s) a test other than `allof`, `anyof` and `not` makes.
fn condition(test: Test, negate: bool) -> Option<Group> {
    if !test.tests.is_empty() {
        return None;
    }
    let parts = Parts::of(test.args)?;
    match test.name.as_str() {
        "header" if parts.has("mime") => {
            parts.only(&["mime", "anychild", "contains"], &["comparator"])?;
            let ok = !negate
                && parts.comparator_is_ours()
                && parts.has("anychild")
                && parts.how()? == MatchKind::Contains
                && parts.lists()?.as_slice()
                    == [
                        ["content-disposition".to_owned()].as_slice(),
                        ["attachment".to_owned()].as_slice(),
                    ];
            ok.then(|| Group::one(RuleCondition::HasAttachment))
        }
        "header" => {
            parts.only(&MATCH_TYPES, &["comparator"])?;
            if !parts.comparator_is_ours() {
                return None;
            }
            let how = parts.how()?;
            let [names, keys] = *parts.lists()?.as_slice() else {
                return None;
            };
            if let ([name], [key]) = (names, keys)
                && !negate
                && how == MatchKind::Contains
                && name.eq_ignore_ascii_case("content-type")
                && key == "multipart/mixed"
            {
                return Some(Group::one(RuleCondition::HasAttachment));
            }
            let mut conditions = Vec::new();
            if how == MatchKind::Contains && is_to_and_cc(names) {
                for key in keys {
                    conditions.push(RuleCondition::To(text(how, key, negate)));
                }
            } else {
                for name in names {
                    for key in keys {
                        conditions.push(if name.eq_ignore_ascii_case("subject") {
                            RuleCondition::Subject(text(how, key, negate))
                        } else if name.eq_ignore_ascii_case("from") && how == MatchKind::Contains {
                            RuleCondition::From(text(how, key, negate))
                        } else {
                            RuleCondition::Header {
                                name: name.clone(),
                                value: text(how, key, negate),
                            }
                        });
                    }
                }
            }
            Some(Group::of(conditions, negate))
        }
        "address" => {
            parts.only(&["is", "matches", "regex", "all"], &["comparator"])?;
            if !parts.comparator_is_ours() {
                return None;
            }
            let how = parts.how()?;
            let [names, keys] = *parts.lists()?.as_slice() else {
                return None;
            };
            let make: fn(TextMatch) -> RuleCondition = match names {
                [name] if name.eq_ignore_ascii_case("from") => RuleCondition::From,
                _ if is_to_and_cc(names) => RuleCondition::To,
                _ => return None,
            };
            let conditions = keys
                .iter()
                .map(|key| make(text(how, key, negate)))
                .collect();
            Some(Group::of(conditions, negate))
        }
        "envelope" => {
            parts.only(
                &["contains", "is", "matches", "regex", "all"],
                &["comparator"],
            )?;
            if !parts.comparator_is_ours() {
                return None;
            }
            let how = parts.how()?;
            let [[part], keys] = *parts.lists()?.as_slice() else {
                return None;
            };
            let make: fn(TextMatch) -> RuleCondition = if part.eq_ignore_ascii_case("from") {
                RuleCondition::EnvelopeFrom
            } else if part.eq_ignore_ascii_case("to") {
                RuleCondition::EnvelopeTo
            } else {
                return None;
            };
            let conditions = keys
                .iter()
                .map(|key| make(text(how, key, negate)))
                .collect();
            Some(Group::of(conditions, negate))
        }
        "body" => {
            parts.only(
                &["contains", "is", "matches", "regex", "text"],
                &["comparator"],
            )?;
            if !parts.has("text") || !parts.comparator_is_ours() {
                return None;
            }
            let how = parts.how()?;
            let [keys] = *parts.lists()?.as_slice() else {
                return None;
            };
            let conditions = keys
                .iter()
                .map(|key| RuleCondition::Body(text(how, key, negate)))
                .collect();
            Some(Group::of(conditions, negate))
        }
        "size" if !negate => {
            parts.only(&["over", "under"], &[])?;
            let [Arg::Number(size)] = parts.positional.as_slice() else {
                return None;
            };
            match (parts.has("over"), parts.has("under")) {
                (true, false) => Some(Group::one(RuleCondition::LargerThan(*size))),
                (false, true) => Some(Group::one(RuleCondition::SmallerThan(*size))),
                _ => None,
            }
        }
        "spamtest" => {
            let (threshold, below) = numeric(&parts)?;
            let at_least = u8::try_from(threshold)
                .ok()
                .filter(|score| (1..=10).contains(score))?;
            Some(Group::one(RuleCondition::SpamScore {
                at_least,
                negated: below != negate,
            }))
        }
        "virustest" => {
            let (threshold, below) = numeric(&parts)?;
            // 2 and up: a virus was found, cured or suspected (RFC 5235).
            (threshold == 2).then(|| {
                Group::one(RuleCondition::Virus {
                    negated: below != negate,
                })
            })
        }
        "duplicate" => {
            parts.only(&[], &["header", "seconds"])?;
            if !parts.positional.is_empty() {
                return None;
            }
            let header = match parts.named.get("header") {
                None => None,
                Some(_) => {
                    let name = parts.string("header")?;
                    if !is_header_name(name) {
                        return None;
                    }
                    Some(name.to_owned())
                }
            };
            let seconds = match parts.named.get("seconds") {
                None => None,
                Some(Arg::Number(seconds)) => Some(u32::try_from(*seconds).ok()?),
                Some(_) => return None,
            };
            Some(Group::one(RuleCondition::Duplicate {
                header,
                seconds,
                negated: negate,
            }))
        }
        _ => None,
    }
}

/// The `To` and `Cc` headers, which `To` conditions test together.
fn is_to_and_cc(names: &[String]) -> bool {
    matches!(names, [first, second]
        if first.eq_ignore_ascii_case("to") && second.eq_ignore_ascii_case("cc"))
}

fn text(how: MatchKind, value: &str, negated: bool) -> TextMatch {
    TextMatch {
        how,
        value: value.to_owned(),
        negated,
    }
}

/// What a `spamtest` or `virustest` asks, as the least score at which the
/// answer is yes and whether it is yes below that score instead. The score
/// is compared as a number (`i;ascii-numeric`), and `:value` says how.
fn numeric(parts: &Parts) -> Option<(u32, bool)> {
    parts.only(&[], &["comparator", "value"])?;
    if parts.string("comparator") != Some(NUMERIC_COMPARATOR) {
        return None;
    }
    let [[score]] = *parts.lists()?.as_slice() else {
        return None;
    };
    let score: u32 = score.parse().ok()?;
    match parts.string("value")? {
        "ge" => Some((score, false)),
        "gt" => Some((score.checked_add(1)?, false)),
        "lt" => Some((score, true)),
        "le" => Some((score.checked_add(1)?, true)),
        _ => None,
    }
}

/// The arguments of a command or test, sorted out.
#[derive(Default)]
struct Parts {
    /// Tags that take nothing: `:contains`, `:copy`, ...
    flags: BTreeSet<String>,
    /// Tags that take a value: `:comparator`, `:zone`, `:value`, `:days`,
    /// `:subject`, `:addresses`, `:from`, `:handle`, `:mailboxid`, ...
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
                "contains" | "is" | "matches" | "regex" | "over" | "under" | "copy" | "create"
                | "mime" | "anychild" | "text" | "last" | "all" => {
                    parts.flags.insert(tag);
                }
                "comparator" | "zone" | "value" | "days" | "seconds" | "subject" | "addresses"
                | "from" | "handle" | "mailboxid" | "header" | "message" | "fcc" => {
                    if parts.named.insert(tag, args.next()?).is_some() {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        Some(parts)
    }

    /// `Some` when the arguments hold no tag but those of `flags` and
    /// `named`.
    fn only(&self, flags: &[&str], named: &[&str]) -> Option<()> {
        let flags_ok = self.flags.iter().all(|flag| flags.contains(&flag.as_str()));
        let named_ok = self.named.keys().all(|tag| named.contains(&tag.as_str()));
        (flags_ok && named_ok).then_some(())
    }

    fn has(&self, flag: &str) -> bool {
        self.flags.contains(flag)
    }

    /// The match type: the one given, `:is` when none is.
    fn how(&self) -> Option<MatchKind> {
        let given: Vec<MatchKind> = [
            ("contains", MatchKind::Contains),
            ("is", MatchKind::Is),
            ("matches", MatchKind::Matches),
            ("regex", MatchKind::Regex),
        ]
        .into_iter()
        .filter(|(flag, _)| self.has(flag))
        .map(|(_, how)| how)
        .collect();
        match given.as_slice() {
            [] => Some(MatchKind::Is),
            [how] => Some(*how),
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

    /// The only positional argument, a string.
    fn one_string(&self) -> Option<&str> {
        let [[string]] = *self.lists()?.as_slice() else {
            return None;
        };
        Some(string)
    }
}
