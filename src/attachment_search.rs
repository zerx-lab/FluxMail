//! Attachment search grammar. Preserve field spelling for editing and resolve
//! inclusive bounds against the caller's calendar, never the system clock.
use fluxmail_proto::{AttachmentCategory as Kind, AttachmentFilter, AttachmentOrder as Sort};
use jiff::{civil::Date, tz::TimeZone};
use serde::{Deserialize, Serialize};

use self::SearchError::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Direction {
    #[default]
    All,
    Received,
    Sent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Period {
    #[default]
    All,
    Today,
    Week,
    Month,
}

/// What a person typed and chose, before relative dates are resolved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct Filters {
    pub query: String,
    pub kind: Kind,
    pub direction: Direction,
    pub period: Period,
    pub sort: Sort,
    pub recent: bool,
}

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchError {
    InvalidSize,
    InvalidDate,
    DateOrder,
    InvalidValue,
    Duplicate,
    InvalidLocal,
    InvalidExtension,
    SizeOrder,
    PeriodConflict,
}

/// Local calendar days including today, not multiples of 24 hours.
pub(crate) struct Window {
    pub today: Date,
    pub days: u8,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Terms {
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
fn value(input: &str) -> Result<(String, &str), SearchError> {
    let Some(quoted) = input.strip_prefix('"') else {
        let (word, rest) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
        return if word.is_empty() {
            Err(InvalidValue)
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
                    return Err(InvalidValue);
                }
                return Ok((word, rest));
            }
            '\\' => word.push(chars.next().ok_or(InvalidValue)?),
            _ => word.push(c),
        }
    }
    Err(InvalidValue)
}

impl Terms {
    pub fn parse(input: &str) -> Result<Self, SearchError> {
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
                        return Err(InvalidLocal);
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
            let (_, tail) = input.split_once(':').ok_or(InvalidValue)?;
            let (word, rest) = value(tail)?;
            if target.is_empty() && word.trim() == word {
                *target = word;
            } else {
                if !target.is_empty() && !key.eq_ignore_ascii_case("size") {
                    return Err(Duplicate);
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

    pub fn resolve(
        self,
        zone: TimeZone,
        window: Option<Window>,
    ) -> Result<AttachmentFilter, SearchError> {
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
                return Err(InvalidExtension);
            }
            filter.extension = Some(ext.to_lowercase());
        }
        for bound in self.size.split_whitespace() {
            size(bound, &mut filter)?;
        }
        if let (Some(min), Some(max)) = (filter.min_size, filter.max_size)
            && min > max
        {
            return Err(SizeOrder);
        }
        let mut dates = window.map(|w| w.bounds(&zone)).transpose()?;
        if !self.after.is_empty() || !self.before.is_empty() {
            let (start, end) = calendar(&self.after, &self.before, &zone)?;
            let (lo, hi) = dates.unwrap_or((i64::MIN, i64::MAX));
            let range = (lo.max(start), hi.min(end));
            if range.0 > range.1 {
                return Err(PeriodConflict);
            }
            dates = Some(range);
        }
        filter.dates = dates;
        Ok(filter)
    }
}

impl Window {
    fn bounds(self, zone: &TimeZone) -> Result<(i64, i64), SearchError> {
        let mut first = self.today;
        for _ in 1..self.days {
            first = first.yesterday().map_err(|_| InvalidDate)?;
        }
        Ok((midnight(first, zone)?, end_of_day(self.today, zone)?))
    }
}

fn midnight(day: Date, zone: &TimeZone) -> Result<i64, SearchError> {
    day.to_zoned_datetime(zone.clone())
        .map(|at| at.timestamp().as_second())
        .map_err(|_| InvalidDate)
}

fn end_of_day(day: Date, zone: &TimeZone) -> Result<i64, SearchError> {
    Ok(midnight(day.tomorrow().map_err(|_| InvalidDate)?, zone)? - 1)
}

fn calendar(after: &str, before: &str, zone: &TimeZone) -> Result<(i64, i64), SearchError> {
    let parse = |s: &str| {
        s.parse::<Date>()
            .ok()
            .filter(|d| d.to_string() == s)
            .ok_or(InvalidDate)
    };
    let start = if after.is_empty() {
        i64::MIN
    } else {
        midnight(parse(after)?, zone)?
    };
    let end = if before.is_empty() {
        i64::MAX
    } else {
        end_of_day(parse(before)?, zone)?
    };
    (start <= end).then_some((start, end)).ok_or(DateOrder)
}

// Match the binary units shown on file rows. Use integer arithmetic so even
// large values keep strict comparisons and fractional bytes round inward.
fn size(input: &str, filter: &mut AttachmentFilter) -> Result<(), SearchError> {
    let amount = input.trim_start_matches(['<', '>', '=']);
    let op = input.strip_suffix(amount).ok_or(InvalidSize)?;
    let number = amount.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit: u128 = match amount
        .strip_prefix(number)
        .ok_or(InvalidSize)?
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "b" => 1,
        "kb" | "kib" => 1 << 10,
        "mb" | "mib" => 1 << 20,
        "gb" | "gib" => 1 << 30,
        _ => return Err(InvalidSize),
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
        return Err(InvalidSize);
    }
    let scale = 10_u128.pow(u32::try_from(decimal.len()).map_err(|_| InvalidSize)?);
    let whole = whole.parse::<u64>().map_err(|_| InvalidSize)?;
    let fraction = if decimal.is_empty() {
        0
    } else {
        decimal.parse::<u128>().map_err(|_| InvalidSize)?
    };
    let bytes = (u128::from(whole) * scale + fraction) * unit;
    let floor = u64::try_from(bytes / scale).map_err(|_| InvalidSize)?;
    let ceil = u64::try_from(bytes.div_ceil(scale)).map_err(|_| InvalidSize)?;
    let (min, max) = match op {
        ">" => (Some(floor.checked_add(1).ok_or(InvalidSize)?), None),
        ">=" => (Some(ceil), None),
        "<" => (None, Some(ceil.checked_sub(1).ok_or(InvalidSize)?)),
        "<=" => (None, Some(floor)),
        "" | "=" if floor == ceil => (Some(floor), Some(floor)),
        _ => return Err(InvalidSize),
    };
    if (min.is_some() && filter.min_size.is_some()) || (max.is_some() && filter.max_size.is_some())
    {
        return Err(Duplicate);
    }
    filter.min_size = min.or(filter.min_size);
    filter.max_size = max.or(filter.max_size);
    Ok(())
}
