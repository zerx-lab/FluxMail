//! Find whole tokens before removing grouping. Never take a substring of a
//! longer number or join digits across lines, words, or punctuation.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use super::pattern;

fn normalize_char(c: char) -> char {
    match c {
        'Ａ'..='Ｚ' | 'ａ'..='ｚ' => char::from_u32(u32::from(c) - 0xfee0).unwrap_or(c),
        '‐' | '‑' | '－' => '-',
        c if c.is_whitespace() => ' ',
        c if !c.is_ascii() && c.general_category() == GeneralCategory::DecimalNumber => {
            // Unicode Nd sets are contiguous runs of 0..9, sometimes adjacent.
            let mut zero = u32::from(c);
            while char::from_u32(zero - 1)
                .is_some_and(|p| p.general_category() == GeneralCategory::DecimalNumber)
            {
                zero -= 1;
            }
            char::from_digit((u32::from(c) - zero) % 10, 10).unwrap_or(c)
        }
        _ => c,
    }
}

pub(super) fn normalize(line: &str) -> Cow<'_, str> {
    if line.is_ascii() && !line.contains('\t') {
        return Cow::Borrowed(line);
    }
    Cow::Owned(line.chars().map(normalize_char).collect())
}

static TOKEN: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"[0-9]+(?:[ -][0-9]+)+|[a-zA-Z0-9]+"));

fn grouped(token: &str) -> bool {
    let mut groups = token.split([' ', '-']);
    let Some(first) = groups.next() else {
        return false;
    };
    let width = first.len();
    width <= 4 && groups.all(|g| g.len() == width) && !(token.contains('-') && token.contains(' '))
}

fn embedded(before: &str, after: &str) -> bool {
    let before = before
        .get(before.ceil_char_boundary(before.len().saturating_sub(256))..)
        .unwrap_or_default();
    let after = after
        .get(..after.floor_char_boundary(256))
        .unwrap_or_default();
    let sep = |c: char| c.is_whitespace() || ",;，。；、（()）<>\"'".contains(c);
    let prefix = before.rsplit(sep).next().unwrap_or_default();
    let suffix = after.split(sep).next().unwrap_or_default();
    // Ignore URLs, query parameters, mailboxes and components of longer IDs.
    prefix.contains(['/', '@', '=', '?', '+', '_'])
        || suffix.contains(['/', '@', '=', '?', '_'])
        || before.ends_with(['-', '$', '€', '£', '¥', '#'])
        || after.starts_with(['-', '%', '元', '円', '₽'])
        || before
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        || after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        || before
            .strip_suffix(['.', ',', ':'])
            .and_then(|s| s.chars().next_back())
            .is_some_and(|c| c.is_ascii_digit())
        || after
            .strip_prefix(['.', ',', ':'])
            .and_then(|s| s.chars().next())
            .is_some_and(|c| c.is_ascii_digit())
}

pub(super) fn scan(line: &str, mut visit: impl FnMut(&str, &str, &str)) {
    let Some(re) = TOKEN.as_ref() else { return };
    for token in re.find_iter(line) {
        let value = token.as_str();
        if !(4..=15).contains(&value.len()) || !value.bytes().any(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some((before, rest)) = line.split_at_checked(token.start()) else {
            continue;
        };
        let Some(after) = rest.get(value.len()..) else {
            continue;
        };
        if embedded(before, after) {
            continue;
        }
        let code = if value.contains([' ', '-']) {
            if !grouped(value) {
                continue;
            }
            Cow::Owned(value.replace([' ', '-'], ""))
        } else {
            Cow::Borrowed(value)
        };
        // An undelimited calendar date is also a perfectly shaped 8-digit code.
        if code.len() == 8
            && let Ok(number) = code.parse::<u32>()
            && (1900..=2199).contains(&(number / 10000))
            && (1..=12).contains(&(number / 100 % 100))
            && (1..=31).contains(&(number % 100))
        {
            continue;
        }
        if (4..=8).contains(&code.len()) {
            visit(&code, before, after);
        }
    }
}
