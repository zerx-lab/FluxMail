//! The picker and the engine must agree about unescaped From lines in old
//! archives. A clock alone can just as easily belong to a body paragraph.

use super::header_lines;
use crate::MessageFormat;

impl MessageFormat {
    /// Whether `rest`, what follows a separator line, is a message: a mail
    /// field stands in its header block, or one of the status headers right
    /// after the line, where mail programs (FluxMail too) put them. Else the
    /// line is one of a body, which some writers do not quote.
    pub fn starts_mbox_message(rest: &[u8]) -> bool {
        header_lines(rest)
            .next()
            .is_some_and(Self::is_status_header)
            || Self::names_mail_field(rest)
    }

    /// Whether the header line starts `Status`, `X-Status` or
    /// `X-Mozilla-Status`, which keep a message's flags in an mbox file.
    pub fn is_status_header(line: &[u8]) -> bool {
        let name = line
            .iter()
            .position(|byte| *byte == b':')
            .and_then(|colon| line.get(..colon))
            .unwrap_or_default()
            .trim_ascii();
        [&b"Status"[..], b"X-Status", b"X-Mozilla-Status"]
            .iter()
            .any(|status| name.eq_ignore_ascii_case(status))
    }
    /// A sender followed by an envelope date. Recognize the customary
    /// asctime form, mail-style dates and numeric dates, without decoding
    /// the sender as UTF-8 or searching arbitrary prose for a timestamp.
    pub fn is_mbox_separator(line: &[u8]) -> bool {
        let Some(rest) = line.strip_prefix(b"From ") else {
            return false;
        };
        let mut words = rest
            .split(u8::is_ascii_whitespace)
            .filter(|word| !word.is_empty());
        let (Some(_sender), Some(mut first)) = (words.next(), words.next()) else {
            return false;
        };
        let weekday = first.strip_suffix(b",").unwrap_or(first);
        if [b"Mon", b"Tue", b"Wed", b"Thu", b"Fri", b"Sat", b"Sun"]
            .iter()
            .any(|name| weekday.eq_ignore_ascii_case(*name))
        {
            first = words.next().unwrap_or_default();
        }
        if first.first().is_some_and(u8::is_ascii_digit) {
            let mut iso = first.splitn(2, |byte| matches!(byte, b'T' | b't'));
            if let (Some(date), Some(time)) = (iso.next(), iso.next()) {
                return numeric_date(date) && clock(time) && envelope_end(words);
            }
        }
        let Some(second) = words.next() else {
            return false;
        };
        if numeric_date(first) {
            return clock(second) && envelope_end(words);
        }
        let (month, day) = if number(first, 1..=31) {
            (second, first)
        } else {
            (first, second)
        };
        if !number(day, 1..=31)
            || ![
                b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct",
                b"Nov", b"Dec",
            ]
            .iter()
            .any(|name| month.eq_ignore_ascii_case(*name))
        {
            return false;
        }
        // Optional seconds and a zone on either side of the year are
        // common. The old "remote from host" suffix needs no parsing.
        let (Some(third), Some(fourth)) = (words.next(), words.next()) else {
            return false;
        };
        let dated = year(third) && clock(fourth)
            || clock(third) && (year(fourth) || zone(fourth) && words.next().is_some_and(year));
        dated && envelope_end(words)
    }
}

fn number(word: &[u8], range: std::ops::RangeInclusive<u8>) -> bool {
    (1..=2).contains(&word.len())
        && word.iter().all(u8::is_ascii_digit)
        && range.contains(&word.iter().fold(0, |n, digit| n * 10 + (digit - b'0')))
}

fn year(word: &[u8]) -> bool {
    matches!(word.len(), 2 | 4) && word.iter().all(u8::is_ascii_digit)
}

fn zone(word: &[u8]) -> bool {
    match word {
        [b'+' | b'-', h, hh, m, mm] | [b'+' | b'-', h, hh, b':', m, mm] => {
            number(&[*h, *hh], 0..=23) && number(&[*m, *mm], 0..=59)
        }
        _ => (1..=5).contains(&word.len()) && word.iter().all(u8::is_ascii_alphabetic),
    }
}

// Mbox writers may append a timezone, routing information, or an envelope
// comment. Source snippets and ordinary sentences often continue instead.
fn envelope_end<'a>(mut words: impl Iterator<Item = &'a [u8]>) -> bool {
    let mut next = words.next();
    if next.is_some_and(zone) {
        next = words.next();
    }
    match next {
        None => true,
        Some(b"remote") => words.next() == Some(b"from"),
        Some(b"forwarded") => words.next() == Some(b"by"),
        Some(word) => word.starts_with(b"("),
    }
}

fn numeric_date(word: &[u8]) -> bool {
    let mut parts = word.split(|byte| matches!(byte, b'-' | b'/'));
    let (Some(a), Some(b), Some(c), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    year(a) && number(b, 1..=12) && number(c, 1..=31)
        || year(c)
            && (number(a, 1..=12) && number(b, 1..=31) || number(a, 1..=31) && number(b, 1..=12))
}

fn clock(word: &[u8]) -> bool {
    let word = if let Some(start) = word.iter().position(|byte| matches!(byte, b'+' | b'-')) {
        let (time, offset) = word.split_at(start);
        if !zone(offset) {
            return false;
        }
        time
    } else {
        word
    };
    let mut parts = word
        .strip_suffix(b"Z")
        .unwrap_or(word)
        .split(|byte| *byte == b':');
    parts.next().is_some_and(|hour| number(hour, 0..=23))
        && parts
            .next()
            .is_some_and(|minute| minute.len() == 2 && number(minute, 0..=59))
        && parts
            .next()
            .is_none_or(|second| second.len() == 2 && number(second, 0..=60))
        && parts.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_envelopes_include_dates_but_timed_sentences_are_body_text() {
        for envelope in [
            "From - Sat Dec  7 08:59:31 2024",
            "From daemon Fri Jul  4 9:30 PDT 97 remote from host",
            "From old@x 1 Jan 2001 16:00 +0200",
            "From <a@x> Thu, 1 Jul 1999 13:00:00 +0200",
            "From a@x Dec 10 21:45:34 2003 -0700",
            "From  MON OCT  4 23:12:08 +0100 1999",
            "From a@x 2020-12-15 00:10:00",
            "From a@x 11/30/1992 00:10",
            "From a@x 2020-12-15T00:10:00Z",
            "From a@x 2020-12-15T00:10:00-06:00",
        ] {
            assert!(
                MessageFormat::is_mbox_separator(envelope.as_bytes()),
                "{envelope}"
            );
        }
        for body in [
            "From now on at 10:30 check your mail.",
            "From yesterday until 14:00",
            "From x 10:30",
            "From code if time == 10:30 then print 2020-12-15",
            "From user Wed Jan 1 10:30 2025 // example",
            "From sender 2025-01-01 10:30 until the end of the day",
            "From test Mon Dec 1 11:60:00 2025",
            "From a@x 2020-13-15 01:00",
            ">From a@x Mon Dec 1 00:00:00 2025",
        ] {
            assert!(!MessageFormat::is_mbox_separator(body.as_bytes()), "{body}");
        }
    }
}
