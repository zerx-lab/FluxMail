//! The junk filter's classifier: what a message is made of ([`tokens`]) and
//! how likely it is junk given what the account learned ([`score`]).
//!
//! The method is Robinson's: each token's share of junk among the messages
//! it appeared in is smoothed toward an unknown token's neutral 0.5 by how
//! few messages that is, the most telling tokens are kept, and Fisher's
//! method combines them into one number between 0 (surely not junk) and 1
//! (surely junk) that, unlike a plain product, stays near 0.5 when the
//! evidence is thin or contradicts itself. Counting messages rather than
//! occurrences keeps one long message from outweighing many short ones.

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use fluxmail_proto::Correspondent;

use crate::{JunkModel, TokenCounts};

/// How many messages of each kind the filter must have learned before it
/// acts: with fewer, a score would be a guess.
pub(crate) const REQUIRED: u32 = 20;

/// The score from which a message is junk.
pub(crate) const THRESHOLD: f64 = 0.9;

/// The most distinct tokens one message gives. Headers and links come
/// first, so a long body cannot crowd them out.
const MAX_TOKENS: usize = 300;

/// The most telling tokens that decide a score.
const MAX_DECIDING: usize = 150;

/// A token whose junk probability lies closer than this to 0.5 says too
/// little to count.
const MIN_DEVIATION: f64 = 0.1;

/// How many messages a token has to appear in for its own record to weigh as
/// much as the neutral guess ([`PRIOR`]) it starts from.
const STRENGTH: f64 = 1.0;

/// The junk probability of a token never seen.
const PRIOR: f64 = 0.5;

/// A word shorter or longer than this (in characters) is not a token.
const MIN_WORD: usize = 3;
const MAX_WORD: usize = 24;

/// A link's host longer than this is not a token.
const MAX_HOST: usize = 80;

/// The distinct tokens of a message, sorted.
///
/// Words are lowercased runs of letters and digits; a run of Chinese,
/// Japanese or Korean characters, which has no spaces, gives its character
/// pairs instead. Numbers alone are left out. The subject and the sender
/// give tokens of their own (`subject:`, `from:`), and so does the host of
/// every link in the text or the HTML (`url:`). `text` is the body's text;
/// `html` only gives links. `signals` are what servers said about the
/// message (see [`crate::parse::spam_signals`]): they count first, so the
/// cap on tokens never drops them.
pub(crate) fn tokens(
    subject: &str,
    from: Option<&Correspondent>,
    text: Option<&str>,
    html: Option<&str>,
    signals: &[String],
) -> Vec<String> {
    let mut found = Found::default();
    // `Break` only says the cap on tokens was reached: what was found stands.
    match collect(&mut found, subject, from, text, html, signals) {
        ControlFlow::Continue(()) | ControlFlow::Break(()) => {}
    }
    found.tokens.into_iter().collect()
}

#[derive(Default)]
struct Found {
    tokens: BTreeSet<String>,
}

impl Found {
    /// Keeps `prefix` and `word` as a token, unless the message gave enough
    /// of them already.
    fn add(&mut self, prefix: &str, word: &str) -> ControlFlow<()> {
        if self.tokens.len() >= MAX_TOKENS {
            return ControlFlow::Break(());
        }
        self.tokens.insert(format!("{prefix}{word}"));
        ControlFlow::Continue(())
    }
}

fn collect(
    found: &mut Found,
    subject: &str,
    from: Option<&Correspondent>,
    text: Option<&str>,
    html: Option<&str>,
    signals: &[String],
) -> ControlFlow<()> {
    for signal in signals {
        found.add("", signal)?;
    }
    words(subject, |word| found.add("subject:", word))?;
    if let Some(from) = from {
        if let Some(name) = &from.name {
            words(name, |word| found.add("from:", word))?;
        }
        let address = from.address.to_lowercase();
        let (local, domain) = address.rsplit_once('@').unwrap_or((&address, ""));
        words(local, |word| found.add("from:", word))?;
        if !domain.is_empty() {
            found.add("from:@", domain)?;
        }
    }
    for source in text.into_iter().chain(html) {
        hosts(source, |host| found.add("url:", host))?;
    }
    if let Some(text) = text {
        words(text, |word| found.add("", word))?;
    }
    ControlFlow::Continue(())
}

/// Whether `ch` belongs to a script written without spaces between words.
fn is_unspaced(ch: char) -> bool {
    matches!(ch,
        '\u{3040}'..='\u{30ff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7af}'
        | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{2fa1f}')
}

/// Calls `visit` with every word of `text` in order, until it breaks.
fn words(text: &str, mut visit: impl FnMut(&str) -> ControlFlow<()>) -> ControlFlow<()> {
    // The word being read, and how many characters it has; one longer than
    // allowed is dropped whole, so what it holds past the limit is not kept.
    let mut word = String::new();
    let mut length = 0_usize;
    // The last character of an unspaced run.
    let mut previous: Option<char> = None;
    for ch in text.chars().flat_map(char::to_lowercase) {
        if is_unspaced(ch) {
            end_word(&mut word, &mut length, &mut visit)?;
            if let Some(before) = previous {
                let mut pair = String::with_capacity(8);
                pair.push(before);
                pair.push(ch);
                visit(&pair)?;
            }
            previous = Some(ch);
        } else if ch.is_alphanumeric() {
            previous = None;
            length += 1;
            if length <= MAX_WORD {
                word.push(ch);
            }
        } else {
            previous = None;
            end_word(&mut word, &mut length, &mut visit)?;
        }
    }
    end_word(&mut word, &mut length, &mut visit)
}

/// Ends the word being read: `visit` it when it is a token, and start over.
fn end_word(
    word: &mut String,
    length: &mut usize,
    visit: &mut impl FnMut(&str) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let kept =
        (MIN_WORD..=MAX_WORD).contains(length) && !word.chars().all(|ch| ch.is_ascii_digit());
    let result = if kept {
        visit(word)
    } else {
        ControlFlow::Continue(())
    };
    word.clear();
    *length = 0;
    result
}

/// Calls `visit` with the host of every link (`scheme://host/...`) in
/// `text`, lowercased, until it breaks.
fn hosts(text: &str, mut visit: impl FnMut(&str) -> ControlFlow<()>) -> ControlFlow<()> {
    for (at, marker) in text.match_indices("://") {
        let Some(rest) = text.get(at + marker.len()..) else {
            continue;
        };
        let host: String = rest
            .chars()
            .take_while(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '-'))
            .flat_map(char::to_lowercase)
            .collect();
        let host = host.trim_matches('.');
        if host.contains('.') && host.chars().count() <= MAX_HOST {
            visit(host)?;
        }
    }
    ControlFlow::Continue(())
}

/// How likely a message with the tokens `model` holds counts for is junk,
/// from 0 to 1. `None` when the filter has not learned [`REQUIRED`]
/// messages of each kind. A message none of whose tokens tells anything
/// scores 0.5.
pub(crate) fn score(model: &JunkModel) -> Option<f64> {
    if model.junk_messages < REQUIRED || model.ham_messages < REQUIRED {
        return None;
    }
    let junk_total = f64::from(model.junk_messages);
    let ham_total = f64::from(model.ham_messages);
    let mut telling: Vec<f64> = model
        .tokens
        .values()
        .map(|counts| probability(*counts, junk_total, ham_total))
        .filter(|probability| (probability - PRIOR).abs() >= MIN_DEVIATION)
        .collect();
    if telling.is_empty() {
        return Some(PRIOR);
    }
    telling.sort_by(|a, b| (b - PRIOR).abs().total_cmp(&(a - PRIOR).abs()));
    telling.truncate(MAX_DECIDING);
    let degrees = u32::try_from(telling.len()).unwrap_or(u32::MAX);
    let (junk_evidence, ham_evidence) = telling
        .iter()
        .fold((0.0_f64, 0.0_f64), |(junk, ham), probability| {
            (junk + (1.0 - probability).ln(), ham + probability.ln())
        });
    let junk = 1.0 - chi_square_tail(-2.0 * junk_evidence, degrees);
    let ham = 1.0 - chi_square_tail(-2.0 * ham_evidence, degrees);
    Some((junk - ham + 1.0) / 2.0)
}

/// The probability that a message with a token is junk: the share of junk
/// among the messages it appeared in, each kind counted per message learned,
/// smoothed toward [`PRIOR`] by how many that were.
fn probability(counts: TokenCounts, junk_total: f64, ham_total: f64) -> f64 {
    let junk_rate = f64::from(counts.junk) / junk_total;
    let ham_rate = f64::from(counts.ham) / ham_total;
    let seen = f64::from(counts.junk) + f64::from(counts.ham);
    let share = junk_rate / (junk_rate + ham_rate);
    (STRENGTH * PRIOR + seen * share) / (STRENGTH + seen)
}

/// The probability that a chi-square variable with `2 * half_degrees`
/// degrees of freedom exceeds `chi_square`.
fn chi_square_tail(chi_square: f64, half_degrees: u32) -> f64 {
    let half = chi_square / 2.0;
    let mut term = (-half).exp();
    let mut sum = term;
    for step in 1..half_degrees {
        term *= half / f64::from(step);
        sum += term;
    }
    sum.min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sender(name: Option<&str>, address: &str) -> Correspondent {
        Correspondent {
            name: name.map(str::to_owned),
            address: address.to_owned(),
        }
    }

    fn tokens_of(subject: &str, from: &str, body: &str) -> Vec<String> {
        tokens(subject, Some(&sender(None, from)), Some(body), None, &[])
    }

    /// The counts a filter holds after learning `junk` and `ham` messages.
    fn learn(junk: &[Vec<String>], ham: &[Vec<String>]) -> JunkModel {
        let mut model = JunkModel {
            enabled: true,
            junk_messages: u32::try_from(junk.len()).unwrap(),
            ham_messages: u32::try_from(ham.len()).unwrap(),
            ..JunkModel::default()
        };
        for token in junk.iter().flatten() {
            model.tokens.entry(token.clone()).or_default().junk += 1;
        }
        for token in ham.iter().flatten() {
            model.tokens.entry(token.clone()).or_default().ham += 1;
        }
        model
    }

    /// The model restricted to the tokens a message has, as storage gives it.
    fn model_for(model: &JunkModel, message: &[String]) -> JunkModel {
        JunkModel {
            tokens: message
                .iter()
                .filter_map(|token| Some((token.clone(), *model.tokens.get(token)?)))
                .collect(),
            ..model.clone()
        }
    }

    fn corpus() -> (Vec<Vec<String>>, Vec<Vec<String>>) {
        let junk = (0..25)
            .map(|n| {
                tokens_of(
                    "Winner! Claim your free prize",
                    &format!("offers{n}@lottery-deals.example"),
                    "Congratulations you are a winner. Click http://win-big.example/now to \
                     claim your free prize and cheap pills today",
                )
            })
            .collect();
        let ham = (0..25)
            .map(|n| {
                tokens_of(
                    "Project meeting agenda",
                    &format!("colleague{n}@work.example"),
                    "Hello, attached is the agenda for tomorrow's project meeting. Please \
                     review the schedule and send your notes before lunch",
                )
            })
            .collect();
        (junk, ham)
    }

    #[test]
    fn tokens_are_lowercase_words_with_prefixed_headers_and_link_hosts() {
        let found = tokens(
            "Re: FREE Prize",
            Some(&sender(Some("Ada Lovelace"), "Ada.L@Example.COM")),
            Some("Visit HTTPS://Shop.Example.com/a?b=1 now, 12345 or 7"),
            Some("<a href=\"http://tracker.example.net/x\">go</a>"),
            &[],
        );
        for expected in [
            "subject:free",
            "subject:prize",
            "from:ada",
            "from:lovelace",
            "from:@example.com",
            "url:shop.example.com",
            "url:tracker.example.net",
            "visit",
            "now",
        ] {
            assert!(
                found.iter().any(|token| token == expected),
                "missing {expected}: {found:?}"
            );
        }
        // "Re" and "or" are too short, and numbers alone say nothing.
        assert!(!found.iter().any(|token| token == "12345" || token == "7"));
        assert!(!found.iter().any(|token| token == "subject:re"));
    }

    #[test]
    fn words_longer_than_a_word_can_be_are_not_tokens() {
        let blob = "a".repeat(MAX_WORD + 1);
        let found = tokens(
            &blob,
            None,
            Some(&format!("{blob} {}", "b".repeat(MAX_WORD))),
            None,
            &[],
        );
        assert_eq!(found, vec!["b".repeat(MAX_WORD)]);
    }

    #[test]
    fn unspaced_scripts_give_character_pairs() {
        let found = tokens("", None, Some("恭喜中奖 now"), None, &[]);
        assert_eq!(found, vec!["now", "中奖", "喜中", "恭喜"]);
    }

    #[test]
    fn a_long_message_gives_a_bounded_number_of_tokens_headers_first() {
        let body: String = (0..2_000).map(|n| format!("word{n} ")).collect();
        let found = tokens(
            "Important subject",
            None,
            Some(&body),
            None,
            &["server:spam-flag=yes".to_owned()],
        );
        assert_eq!(found.len(), MAX_TOKENS);
        assert!(found.iter().any(|token| token == "subject:important"));
        assert!(found.iter().any(|token| token == "subject:subject"));
        assert!(found.iter().any(|token| token == "server:spam-flag=yes"));
    }

    #[test]
    fn a_known_corpus_separates_junk_from_ham() {
        let (junk, ham) = corpus();
        let model = learn(&junk, &ham);

        let spam = tokens_of(
            "Free prize winner",
            "offers99@lottery-deals.example",
            "You are a winner, click http://win-big.example/later to claim cheap pills",
        );
        let wanted = tokens_of(
            "Agenda for the meeting",
            "colleague99@work.example",
            "Please review the project schedule before the meeting",
        );
        let spam = score(&model_for(&model, &spam)).unwrap();
        let wanted = score(&model_for(&model, &wanted)).unwrap();
        assert!(spam >= THRESHOLD, "junk scored {spam}");
        assert!(wanted <= 1.0 - THRESHOLD, "ham scored {wanted}");
    }

    #[test]
    fn a_message_of_unknown_tokens_scores_neutral() {
        let (junk, ham) = corpus();
        let model = learn(&junk, &ham);
        let strange = tokens_of(
            "zebra quartz",
            "nobody@elsewhere.example",
            "xylophone quokka",
        );
        let score = score(&model_for(&model, &strange)).unwrap();
        assert!((score - PRIOR).abs() < 1e-9, "scored {score}");
    }

    #[test]
    fn mixed_evidence_stays_below_the_threshold() {
        let (junk, ham) = corpus();
        let model = learn(&junk, &ham);
        let mixed = tokens_of(
            "Free prize meeting",
            "colleague99@work.example",
            "Agenda: winner of the project schedule, claim your notes",
        );
        let score = score(&model_for(&model, &mixed)).unwrap();
        assert!(score < THRESHOLD, "mixed message scored {score}");
    }

    #[test]
    fn a_token_seen_once_weighs_less_than_one_seen_often() {
        let once = probability(TokenCounts { junk: 1, ham: 0 }, 25.0, 25.0);
        let often = probability(TokenCounts { junk: 20, ham: 0 }, 25.0, 25.0);
        assert!(0.5 < once && once < often && often < 1.0);
        // Equal rates in both kinds say nothing, however often.
        let even = probability(TokenCounts { junk: 20, ham: 20 }, 25.0, 25.0);
        assert!((even - 0.5).abs() < 1e-9);
    }

    #[test]
    fn nothing_is_judged_before_enough_of_each_kind_was_learned() {
        let (junk, ham) = corpus();
        let model = learn(&junk[..19], &ham);
        assert_eq!(score(&model), None);
        let model = learn(&junk, &ham[..19]);
        assert_eq!(score(&model), None);
        assert!(score(&learn(&junk[..20], &ham[..20])).is_some());
    }

    #[test]
    fn chi_square_tail_matches_known_values() {
        // With 2 degrees of freedom the tail is e^(-x/2).
        assert!((chi_square_tail(2.0, 1) - (-1.0_f64).exp()).abs() < 1e-12);
        assert!((chi_square_tail(0.0, 5) - 1.0).abs() < 1e-12);
        // 4 degrees: e^(-x/2) (1 + x/2).
        assert!((chi_square_tail(6.0, 2) - (-3.0_f64).exp() * 4.0).abs() < 1e-12);
    }
}
