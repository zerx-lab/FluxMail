//! How a text condition matches (see [`TextMatch`]) when the engine runs the
//! rules itself. Letter case never matters.
//!
//! `:matches` wildcards are Sieve's (RFC 5228 section 2.7.1): `*` is any run
//! of characters, `?` any one, and a backslash takes the next character as
//! it is. A regular expression is a Rust one (the `regex` crate's syntax,
//! which a Sieve `:regex` of the usual kind reads the same), found anywhere
//! in the text unless it is anchored.

use std::collections::BTreeMap;

use fluxmail_proto::{MatchKind, Rule, RuleCondition, TextMatch};
use regex::{Regex, RegexBuilder};

/// How much memory a compiled regular expression may take: a pattern a
/// person wrote is nowhere near, one made to hog memory is refused.
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// The text conditions of `rule`'s conditions.
fn texts(rule: &Rule) -> impl Iterator<Item = &TextMatch> {
    rule.conditions
        .iter()
        .filter_map(|condition| match condition {
            RuleCondition::From(text)
            | RuleCondition::To(text)
            | RuleCondition::Subject(text)
            | RuleCondition::Body(text)
            | RuleCondition::EnvelopeFrom(text)
            | RuleCondition::EnvelopeTo(text)
            | RuleCondition::Header { value: text, .. } => Some(text),
            _ => None,
        })
}

/// Compiles `pattern` the way conditions match it.
pub(super) fn compile(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
}

/// Refuses a rule whose regular expression does not compile.
pub(super) fn check(rule: &Rule) -> Result<(), String> {
    for text in texts(rule) {
        if text.how == MatchKind::Regex
            && let Err(error) = compile(&text.value)
        {
            return Err(format!(
                "{:?} is not a regular expression: {error}",
                text.value
            ));
        }
    }
    Ok(())
}

/// The compiled regular expressions of the rules that run.
#[derive(Default)]
pub(super) struct Matchers(BTreeMap<String, Regex>);

impl Matchers {
    /// Compiles what `rules` name. A pattern that does not compile cannot
    /// have been kept (see [`check`]) and, if it is there anyway, never
    /// matches.
    pub(super) fn of(rules: &[Rule]) -> Self {
        let mut compiled = BTreeMap::new();
        for text in rules.iter().flat_map(texts) {
            if text.how != MatchKind::Regex || compiled.contains_key(&text.value) {
                continue;
            }
            match compile(&text.value) {
                Ok(regex) => {
                    compiled.insert(text.value.clone(), regex);
                }
                Err(error) => log::warn!(
                    "the regular expression {:?} is unusable: {error}",
                    text.value
                ),
            }
        }
        Self(compiled)
    }

    /// Whether any of `candidates` matches `wanted`; `negated` turns that
    /// around.
    pub(super) fn holds<'a>(
        &self,
        wanted: &TextMatch,
        candidates: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        let mut candidates = candidates.into_iter();
        let matched = match wanted.how {
            MatchKind::Regex => {
                let regex = self.0.get(&wanted.value);
                candidates.any(|text| regex.is_some_and(|regex| regex.is_match(text)))
            }
            MatchKind::Matches => {
                let pattern = pieces(&wanted.value.to_lowercase());
                candidates.any(|text| {
                    let text: Vec<char> = text.to_lowercase().chars().collect();
                    wildcard(&pattern, &text)
                })
            }
            MatchKind::Contains => {
                let needle = wanted.value.to_lowercase();
                candidates.any(|text| text.to_lowercase().contains(&needle))
            }
            MatchKind::Is => {
                let needle = wanted.value.to_lowercase();
                candidates.any(|text| text.to_lowercase() == needle)
            }
        };
        matched != wanted.negated
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Piece {
    Literal(char),
    /// `?`
    One,
    /// `*`
    Run,
}

fn pieces(pattern: &str) -> Vec<Piece> {
    let mut pieces = Vec::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        pieces.push(match ch {
            '*' => Piece::Run,
            '?' => Piece::One,
            '\\' => Piece::Literal(chars.next().unwrap_or('\\')),
            ch => Piece::Literal(ch),
        });
    }
    pieces
}

/// Whether `text` is what `pattern` describes, whole.
fn wildcard(pattern: &[Piece], text: &[char]) -> bool {
    let (mut at_pattern, mut at_text) = (0, 0);
    // Where the last `*` was, and how much of the text it has taken.
    let mut run: Option<(usize, usize)> = None;
    while at_text < text.len() {
        let piece = pattern.get(at_pattern);
        let here = text.get(at_text);
        match piece {
            Some(Piece::Literal(ch)) if here == Some(ch) => {
                at_pattern += 1;
                at_text += 1;
            }
            Some(Piece::One) => {
                at_pattern += 1;
                at_text += 1;
            }
            Some(Piece::Run) => {
                run = Some((at_pattern, at_text));
                at_pattern += 1;
            }
            _ => match run {
                Some((star, taken)) => {
                    at_pattern = star + 1;
                    at_text = taken + 1;
                    run = Some((star, taken + 1));
                }
                None => return false,
            },
        }
    }
    pattern
        .get(at_pattern..)
        .is_some_and(|rest| rest.iter().all(|piece| *piece == Piece::Run))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(how: MatchKind, value: &str, negated: bool) -> TextMatch {
        TextMatch {
            how,
            value: value.to_owned(),
            negated,
        }
    }

    fn matches(pattern: &str, subject: &str) -> bool {
        Matchers::default().holds(&text(MatchKind::Matches, pattern, false), [subject])
    }

    #[test]
    fn wildcards_are_sieves_star_question_mark_and_backslash() {
        assert!(matches("*", ""));
        assert!(matches("a*c", "abbbc"));
        assert!(matches("a*c", "ac"));
        assert!(!matches("a*c", "abbbd"));
        assert!(matches("*@example.com", "Ada@EXAMPLE.com"));
        assert!(matches("a?c", "abc"));
        assert!(!matches("a?c", "ac"));
        assert!(!matches("a?c", "abbc"));
        assert!(matches("a\\*c", "a*c"));
        assert!(!matches("a\\*c", "abc"));
        assert!(matches("*a*b*", "xxaxxbxx"));
        assert!(!matches("*a*b*", "xxbxxaxx"));
        // The whole text must match, not a part of it.
        assert!(!matches("abc", "xabcx"));
        assert!(matches("日*語", "日本語"));
    }

    #[test]
    fn a_negated_wildcard_holds_where_no_candidate_matches() {
        let wanted = text(MatchKind::Matches, "a*", true);
        let none = Matchers::default();
        assert!(!none.holds(&wanted, ["abc", "xyz"]));
        assert!(none.holds(&wanted, ["xyz"]));
        assert!(none.holds(&wanted, []));
    }

    fn rule_with(how: MatchKind, value: &str) -> Rule {
        Rule {
            id: None,
            name: String::new(),
            enabled: true,
            all: true,
            conditions: vec![RuleCondition::Subject(text(how, value, false))],
            actions: Vec::new(),
            stop: false,
        }
    }

    #[test]
    fn a_regular_expression_is_found_anywhere_and_ignores_letter_case() {
        let rules = [rule_with(MatchKind::Regex, r"invoice\s+#\d+")];
        let matchers = Matchers::of(&rules);
        let wanted = text(MatchKind::Regex, r"invoice\s+#\d+", false);
        assert!(matchers.holds(&wanted, ["Your INVOICE  #42 is due"]));
        assert!(!matchers.holds(&wanted, ["Your invoice is due"]));
        let anchored = text(MatchKind::Regex, r"invoice\s+#\d+", true);
        assert!(matchers.holds(&anchored, ["Your invoice is due"]));
    }

    #[test]
    fn a_regular_expression_that_does_not_compile_is_refused_and_never_matches() {
        let broken = rule_with(MatchKind::Regex, "(unclosed");
        assert!(check(&broken).unwrap_err().contains("(unclosed"));
        assert!(check(&rule_with(MatchKind::Regex, "fine+")).is_ok());
        let matchers = Matchers::of(&[broken]);
        assert!(!matchers.holds(&text(MatchKind::Regex, "(unclosed", false), ["(unclosed"]));
    }
}
