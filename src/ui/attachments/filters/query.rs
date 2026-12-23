//! The search box is the sole committed copy of the advanced fields. The sheet
//! edits their spelling (including size operators), not a second set of bounds.
use fluxmail_proto::AttachmentFilter;
use jiff::{civil::Date, tz::TimeZone};

use super::Period;
use crate::ui;

#[cfg(test)]
mod tests;

const SIZE: &str = "attachment_filter.invalid_size";
const DATE: &str = "attachment_filter.invalid_date";
const ORDER: &str = "attachment_filter.date_order";
const VALUE: &str = "attachment_filter.invalid_value";
const DUPLICATE: &str = "attachment_filter.duplicate";

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Terms {
    pub words: String,
    pub extension: String,
    pub size: String,
    pub from: String,
    pub to: String,
    pub after: String,
    pub before: String,
    pub local: bool,
}

fn append(text: &mut String, word: &str) {
    if !text.is_empty() {
        text.push(' ');
    }
    text.push_str(word);
}

// Quoting belongs to named fields only. Ordinary text (including filenames
// with colons and quote marks) keeps the catalog's existing token semantics.
fn value(input: &str) -> Result<(String, &str), &'static str> {
    let Some(quoted) = input.strip_prefix('"') else {
        let (word, rest) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
        return if word.is_empty() {
            Err(VALUE)
        } else {
            Ok((word.to_owned(), rest))
        };
    };
    let mut chars = quoted.chars();
    let mut word = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                let rest = chars.as_str();
                if word.trim().is_empty()
                    || (!rest.is_empty() && !rest.starts_with(char::is_whitespace))
                {
                    return Err(VALUE);
                }
                return Ok((word, rest));
            }
            '\\' => word.push(chars.next().ok_or(VALUE)?),
            _ => word.push(c),
        }
    }
    Err(VALUE)
}

impl Terms {
    pub fn parse(input: &str) -> Result<Self, &'static str> {
        let mut input = input.trim_end();
        let mut terms = Self::default();
        while !input.is_empty() {
            input = input.trim_start();
            let (token, rest) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
            let Some((key, field)) = token.split_once(':') else {
                append(&mut terms.words, token);
                input = rest;
                continue;
            };
            let target = match key.to_ascii_lowercase().as_str() {
                "type" => &mut terms.extension,
                "size" => &mut terms.size,
                "from" => &mut terms.from,
                "to" => &mut terms.to,
                "after" => &mut terms.after,
                "before" => &mut terms.before,
                "is" => {
                    if !field.eq_ignore_ascii_case("local") {
                        return Err("attachment_filter.invalid_local");
                    }
                    terms.local = true;
                    input = rest;
                    continue;
                }
                _ => {
                    append(&mut terms.words, token);
                    input = rest;
                    continue;
                }
            };
            let (_, tail) = input.split_once(':').ok_or(VALUE)?;
            let (word, rest) = value(tail)?;
            if target.is_empty() && word.trim() == word {
                *target = word;
            } else {
                if !target.is_empty() && !key.eq_ignore_ascii_case("size") {
                    return Err(DUPLICATE);
                }
                append(target, word.trim());
            }
            input = rest;
        }
        Ok(terms)
    }

    pub fn count(&self) -> usize {
        [
            &self.extension,
            &self.size,
            &self.from,
            &self.to,
            &self.after,
            &self.before,
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .count()
            + usize::from(self.local)
    }

    pub fn render(self) -> String {
        let mut query = self.words;
        let mut add = |prefix, word: &str| {
            let word = word.trim();
            if word.is_empty() {
                return;
            }
            append(&mut query, prefix);
            if word.contains(char::is_whitespace) || word.contains('"') {
                query.push('"');
                for c in word.chars() {
                    if matches!(c, '"' | '\\') {
                        query.push('\\');
                    }
                    query.push(c);
                }
                query.push('"');
            } else {
                query.push_str(word);
            }
        };
        add("type:", &self.extension);
        for bound in self.size.split_whitespace() {
            add("size:", bound);
        }
        add("from:", &self.from);
        add("to:", &self.to);
        add("after:", &self.after);
        add("before:", &self.before);
        if self.local {
            append(&mut query, "is:local");
        }
        query
    }

    pub fn resolve(self, period: Period) -> Result<AttachmentFilter, &'static str> {
        let mut filter = AttachmentFilter {
            query: self.words,
            local_only: self.local,
            from: (!self.from.is_empty()).then_some(self.from),
            to: (!self.to.is_empty()).then_some(self.to),
            ..Default::default()
        };
        if !self.extension.is_empty() {
            let ext = self.extension.strip_prefix('.').unwrap_or(&self.extension);
            if ext.split('.').any(str::is_empty)
                || ext
                    .chars()
                    .any(|c| !(c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+')))
            {
                return Err("attachment_filter.invalid_extension");
            }
            filter.extension = Some(ext.to_lowercase());
        }
        for bound in self.size.split_whitespace() {
            size(bound, &mut filter)?;
        }
        if let (Some(min), Some(max)) = (filter.min_size, filter.max_size)
            && min > max
        {
            return Err("attachment_filter.size_order");
        }
        let window = match period {
            Period::All => None,
            Period::Today => ui::attachment_date_range(1),
            Period::Week => ui::attachment_date_range(7),
            Period::Month => ui::attachment_date_range(30),
        };
        let mut dates = window.map(|range| (range.start, range.end - 1));
        if !self.after.is_empty() || !self.before.is_empty() {
            let zone = ui::date::local_zone();
            let (start, end) = calendar(&self.after, &self.before, zone)?;
            let (lo, hi) = dates.unwrap_or((i64::MIN, i64::MAX));
            let range = (lo.max(start), hi.min(end));
            if range.0 > range.1 {
                return Err("attachment_filter.period_conflict");
            }
            dates = Some(range);
        }
        filter.dates = dates;
        Ok(filter)
    }
}

fn calendar(after: &str, before: &str, zone: TimeZone) -> Result<(i64, i64), &'static str> {
    let parse = |s: &str| {
        s.parse::<Date>()
            .ok()
            .filter(|d| d.to_string() == s)
            .ok_or(DATE)
    };
    let midnight = |day: Date| {
        day.to_zoned_datetime(zone.clone())
            .map(|at| at.timestamp().as_second())
            .map_err(|_| DATE)
    };
    let start = if after.is_empty() {
        i64::MIN
    } else {
        midnight(parse(after)?)?
    };
    let end = if before.is_empty() {
        i64::MAX
    } else {
        midnight(parse(before)?.tomorrow().map_err(|_| DATE)?)? - 1
    };
    (start <= end).then_some((start, end)).ok_or(ORDER)
}

// Match the binary units shown on file rows. Use integer arithmetic so even
// large values keep strict comparisons and fractional bytes round inward.
fn size(input: &str, filter: &mut AttachmentFilter) -> Result<(), &'static str> {
    let amount = input.trim_start_matches(['<', '>', '=']);
    let op = input.strip_suffix(amount).ok_or(SIZE)?;
    let number = amount.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit: u128 = match amount
        .strip_prefix(number)
        .ok_or(SIZE)?
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "b" => 1,
        "kb" | "kib" => 1 << 10,
        "mb" | "mib" => 1 << 20,
        "gb" | "gib" => 1 << 30,
        _ => return Err(SIZE),
    };
    let (whole, decimal) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty()
        || number.ends_with('.')
        || decimal.len() > 9
        || !whole
            .bytes()
            .chain(decimal.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(SIZE);
    }
    let scale = 10_u128.pow(u32::try_from(decimal.len()).map_err(|_| SIZE)?);
    let whole = whole.parse::<u64>().map_err(|_| SIZE)?;
    let fraction = if decimal.is_empty() {
        0
    } else {
        decimal.parse::<u128>().map_err(|_| SIZE)?
    };
    let bytes = (u128::from(whole) * scale + fraction) * unit;
    let floor = u64::try_from(bytes / scale).map_err(|_| SIZE)?;
    let ceil = u64::try_from(bytes.div_ceil(scale)).map_err(|_| SIZE)?;
    let (min, max) = match op {
        ">" => (Some(floor.checked_add(1).ok_or(SIZE)?), None),
        ">=" => (Some(ceil), None),
        "<" => (None, Some(ceil.checked_sub(1).ok_or(SIZE)?)),
        "<=" => (None, Some(floor)),
        "" | "=" if floor == ceil => (Some(floor), Some(floor)),
        _ => return Err(SIZE),
    };
    if (min.is_some() && filter.min_size.is_some()) || (max.is_some() && filter.max_size.is_some())
    {
        return Err(DUPLICATE);
    }
    filter.min_size = min.or(filter.min_size);
    filter.max_size = max.or(filter.max_size);
    Ok(())
}
