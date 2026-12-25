//! Commands as the client sends them: text and literals, with strings
//! quoted or sent as literals as their content requires, and uid sets cut
//! to the length servers must accept.

use std::borrow::Cow;
use std::ops::RangeInclusive;

use fluxmail_engine::{RemoteError, Uid};

use crate::error::protocol;

/// The longest uid set one command carries. Servers must take command
/// lines of 8000 bytes (RFC 7162 section 4); the rest of the line is the
/// tag and the command, under 100.
pub(crate) const MAX_SET_BYTES: usize = 7_000;

/// The most uids taken out of one answer: as many as the longest line can
/// list one by one. A range names billions in a few bytes, so without a
/// limit a short answer could take all memory.
const MAX_UIDS: u64 = 8 * 1024 * 1024;

/// One command, in the pieces the client sends: the text up to a literal,
/// the literal, the text after it. It holds secrets (`LOGIN`), so it has
/// no `Debug`.
#[derive(Clone)]
pub(crate) struct Command<'a> {
    pub(crate) parts: Vec<Part<'a>>,
}

#[derive(Clone)]
pub(crate) enum Part<'a> {
    Text(String),
    /// A literal; `binary` sends it as `~{n}` (RFC 3516), which may hold
    /// NUL bytes.
    Literal {
        bytes: Cow<'a, [u8]>,
        binary: bool,
    },
}

impl<'a> Command<'a> {
    /// A command named `name` (`UID FETCH`, `SELECT`).
    pub(crate) fn new(name: &str) -> Self {
        Self {
            parts: vec![Part::Text(name.to_owned())],
        }
    }

    /// Appends text as it is, after a space: sets, parenthesized lists,
    /// keywords.
    #[must_use]
    pub(crate) fn arg(mut self, text: &str) -> Self {
        self.push_text(" ");
        self.push_text(text);
        self
    }

    /// Appends text as it is, without a space.
    #[must_use]
    pub(crate) fn raw(mut self, text: &str) -> Self {
        self.push_text(text);
        self
    }

    /// Appends a mailbox name as a quoted string; a name no quoted string
    /// can hold is refused.
    pub(crate) fn mailbox(mut self, name: &str) -> Result<Self, RemoteError> {
        let quoted = quote(name)?;
        self.push_text(" ");
        self.push_text(&quoted);
        Ok(self)
    }

    /// Appends a string argument: quoted when it can be, else as a
    /// literal. A quoted string holds neither line breaks nor, unless the
    /// session enabled UTF8=ACCEPT (`utf8`), characters beyond ASCII.
    pub(crate) fn string(
        mut self,
        value: impl Into<Cow<'a, str>>,
        utf8: bool,
    ) -> Result<Self, RemoteError> {
        let value = value.into();
        if value.contains('\0') {
            return Err(protocol("a string argument cannot hold a NUL character"));
        }
        self.push_text(" ");
        let quotable = !value.contains(['\r', '\n']) && (utf8 || value.is_ascii());
        if quotable {
            self.push_quoted(&value);
        } else {
            let bytes = match value {
                Cow::Borrowed(text) => Cow::Borrowed(text.as_bytes()),
                Cow::Owned(text) => Cow::Owned(text.into_bytes()),
            };
            self.parts.push(Part::Literal {
                bytes,
                binary: false,
            });
        }
        Ok(self)
    }

    /// Appends a literal as it is (the caller adds the space before it);
    /// the text that follows continues after its data.
    #[must_use]
    pub(crate) fn literal(mut self, bytes: &'a [u8], binary: bool) -> Self {
        self.parts.push(Part::Literal {
            bytes: Cow::Borrowed(bytes),
            binary,
        });
        self
    }

    fn push_text(&mut self, text: &str) {
        match self.parts.last_mut() {
            Some(Part::Text(last)) => last.push_str(text),
            _ => self.parts.push(Part::Text(text.to_owned())),
        }
    }

    fn push_quoted(&mut self, value: &str) {
        self.push_text(&quoted(value));
    }

    /// Whether the command's name starts with `name` (`UID FETCH`).
    pub(crate) fn is(&self, name: &str) -> bool {
        matches!(self.parts.first(), Some(Part::Text(text)) if text.starts_with(name))
    }

    /// Whether the command holds a literal, which the server must accept
    /// before the rest follows.
    pub(crate) fn has_literal(&self) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, Part::Literal { .. }))
    }

    /// The command as a line, literals shown as `{n}`: for tests and logs.
    #[cfg(test)]
    pub(crate) fn line(&self) -> String {
        let mut line = String::new();
        for part in &self.parts {
            match part {
                Part::Text(text) => line.push_str(text),
                Part::Literal { bytes, binary } => {
                    line.push_str(&format!(
                        "{}{{{}}}",
                        if *binary { "~" } else { "" },
                        bytes.len()
                    ));
                }
            }
        }
        line
    }
}

/// `name` as a quoted string (RFC 3501 section 4.3); a name no quoted
/// string can hold is refused.
pub(crate) fn quote(name: &str) -> Result<String, RemoteError> {
    if name.contains(['\0', '\r', '\n']) {
        return Err(protocol(
            "a mailbox name cannot hold a NUL or line break character",
        ));
    }
    Ok(quoted(name))
}

/// `value` between quotes, `"` and `\` escaped.
fn quoted(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

/// `uids` as the sets of uids commands take (`1:3,5`), ascending, without
/// duplicates, each set short enough for one command line.
pub(crate) fn uid_sets(uids: &[Uid]) -> Vec<String> {
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();

    let mut sets = Vec::new();
    let mut set = String::new();
    let mut run = sorted.iter().copied();
    let Some(mut first) = run.next() else {
        return sets;
    };
    let mut last = first;
    for uid in run {
        if uid == last.saturating_add(1) {
            last = uid;
        } else {
            push_run(first, last, &mut set, &mut sets);
            first = uid;
            last = uid;
        }
    }
    push_run(first, last, &mut set, &mut sets);
    if !set.is_empty() {
        sets.push(set);
    }
    sets
}

/// The uids of `ranges`, ascending ranges in any order, as a sorted list.
/// Ranges that name more than a server could hold in a mailbox and list are
/// refused.
pub(crate) fn expand(ranges: &[RangeInclusive<Uid>]) -> Result<Vec<Uid>, RemoteError> {
    let named = ranges
        .iter()
        .filter(|range| !range.is_empty())
        .map(|range| u64::from(range.end().saturating_sub(*range.start())).saturating_add(1))
        .fold(0, u64::saturating_add);
    if named > MAX_UIDS {
        return Err(protocol(format!(
            "the server's answer names {named} messages, more than a mailbox can hold"
        )));
    }
    let mut uids: Vec<Uid> = ranges.iter().flat_map(Clone::clone).collect();
    uids.sort_unstable();
    uids.dedup();
    Ok(uids)
}

/// The `count` highest uids of `ranges` (ascending, disjoint), ascending,
/// without expanding what is not needed.
pub(crate) fn top_uids(ranges: &[RangeInclusive<Uid>], count: usize) -> Vec<Uid> {
    let mut top: Vec<Uid> = Vec::new();
    for range in ranges.iter().rev() {
        let want = count.saturating_sub(top.len());
        if want == 0 {
            break;
        }
        top.extend(range.clone().rev().take(want));
    }
    top.reverse();
    top
}

/// The `(from, to)` pairs of a `COPYUID` code: the nth uid of `from` went
/// to the nth uid of `to`. At most `most`, the messages that were sent: the
/// ranges can name far more.
pub(crate) fn pairs(
    from: &[RangeInclusive<Uid>],
    to: &[RangeInclusive<Uid>],
    most: usize,
) -> Vec<(Uid, Uid)> {
    from.iter()
        .flat_map(Clone::clone)
        .zip(to.iter().flat_map(Clone::clone))
        .take(most)
        .collect()
}

/// Adds the uids `first..=last` to `set`, starting a new set when it would
/// grow past the limit.
fn push_run(first: Uid, last: Uid, set: &mut String, sets: &mut Vec<String>) {
    let part = if first == last {
        first.to_string()
    } else {
        format!("{first}:{last}")
    };
    if !set.is_empty() && set.len() + 1 + part.len() > MAX_SET_BYTES {
        sets.push(std::mem::take(set));
    }
    if !set.is_empty() {
        set.push(',');
    }
    set.push_str(&part);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_become_ranges_and_singles_stay() {
        assert_eq!(uid_sets(&[7, 8, 9, 12, 20, 21]), ["7:9,12,20:21"]);
        assert_eq!(uid_sets(&[5, 3, 4, 3]), ["3:5"]);
        assert!(uid_sets(&[]).is_empty());
    }

    #[test]
    fn the_highest_uids_come_from_the_end_of_the_ranges() {
        let ranges = [1..=5, 9..=9, 20..=30];
        assert_eq!(top_uids(&ranges, 3), [28, 29, 30]);
        let mut expected = vec![5, 9];
        expected.extend(20..=30);
        assert_eq!(top_uids(&ranges, 13), expected);
        assert_eq!(top_uids(&ranges, 100).len(), 17);
        assert!(top_uids(&ranges, 0).is_empty());
        assert!(top_uids(&[], 5).is_empty());
    }

    #[test]
    fn copy_uid_pairs_follow_the_order_of_both_sets() {
        assert_eq!(
            pairs(&[304..=304, 319..=320], &[3956..=3956, 3957..=3958], 3),
            [(304, 3956), (319, 3957), (320, 3958)]
        );
        assert_eq!(expand(&[5..=6, 1..=2, 2..=3]).unwrap(), [1, 2, 3, 5, 6]);
    }

    #[test]
    fn long_sets_are_cut_to_the_line_limit() {
        // Every other uid: no runs, so each takes its digits and a comma.
        let uids: Vec<Uid> = (0..4000).map(|n| 1_000_000 + n * 2).collect();
        let sets = uid_sets(&uids);
        assert!(sets.len() > 1);
        assert!(sets.iter().all(|set| set.len() <= MAX_SET_BYTES));
        let total: usize = sets.iter().map(|set| set.split(',').count()).sum();
        assert_eq!(total, uids.len());
    }

    #[test]
    fn strings_are_quoted_until_they_cannot_be() {
        let command = Command::new("SEARCH")
            .string("plain \"q\"", false)
            .unwrap()
            .string("Grüße", false)
            .unwrap()
            .string("Grüße", true)
            .unwrap()
            .string("two\r\nlines", true)
            .unwrap();
        assert_eq!(
            command.line(),
            "SEARCH \"plain \\\"q\\\"\" {7} \"Grüße\" {10}"
        );
        assert!(command.has_literal());
        assert!(Command::new("X").string("a\0b", false).is_err());
    }

    #[test]
    fn mailbox_names_are_always_quoted_and_checked() {
        let command = Command::new("SELECT").mailbox("A\\b").unwrap();
        assert_eq!(command.line(), "SELECT \"A\\\\b\"");
        assert!(Command::new("SELECT").mailbox("a\nb").is_err());
    }
}
