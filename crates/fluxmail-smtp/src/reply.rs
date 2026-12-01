//! Replies (RFC 5321 section 4.2) and the enhanced status codes that lead
//! their text (RFC 2034, RFC 3463).

use std::fmt;

/// How much of a reply's text an error message quotes.
const QUOTE_LIMIT: usize = 300;

/// One reply: a three-digit code and the text of each of its lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reply {
    pub(crate) code: u16,
    /// The text after the code, one entry per line of the reply.
    pub(crate) lines: Vec<String>,
}

impl Reply {
    /// A 2xx reply: the command succeeded.
    pub(crate) fn is_positive(&self) -> bool {
        (200..300).contains(&self.code)
    }

    /// The enhanced status code the first line starts with, if it has one.
    pub(crate) fn enhanced(&self) -> Option<Enhanced> {
        Enhanced::parse(self.lines.first()?)
    }
}

/// Quotes the code and the text, clipped: a server controls how long its
/// reply is.
impl fmt::Display for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code)?;
        let mut left = QUOTE_LIMIT;
        for line in self.lines.iter().filter(|line| !line.is_empty()) {
            if left == 0 {
                return f.write_str("...");
            }
            f.write_str(" ")?;
            for (shown, c) in line.chars().enumerate() {
                if shown == left {
                    return f.write_str("...");
                }
                write!(f, "{c}")?;
            }
            left = left.saturating_sub(line.chars().count());
        }
        Ok(())
    }
}

/// An enhanced status code, `class.subject.detail` (RFC 3463).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Enhanced {
    /// 2 success, 4 persistent transient failure, 5 permanent failure.
    pub(crate) class: u8,
    /// 7 is security or policy (RFC 3463 section 3.8).
    pub(crate) subject: u16,
    pub(crate) detail: u16,
}

impl Enhanced {
    /// The code at the start of `text`, when `text` starts with one.
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split(' ').next()?.split('.');
        let class = u8::try_from(number(parts.next()?)?).ok()?;
        let subject = number(parts.next()?)?;
        let detail = number(parts.next()?)?;
        if parts.next().is_some() || !matches!(class, 2 | 4 | 5) {
            return None;
        }
        Some(Self {
            class,
            subject,
            detail,
        })
    }
}

/// One to three decimal digits.
fn number(part: &str) -> Option<u16> {
    if (1..=3).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()) {
        part.parse().ok()
    } else {
        None
    }
}

/// Splits one reply line: its code, whether it is the last line of the
/// reply (`250 `, not `250-`), and where its text starts.
pub(crate) fn split_line(line: &str) -> Option<(u16, bool, usize)> {
    let digits = line.get(..3)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let code: u16 = digits.parse().ok()?;
    if !(100..600).contains(&code) {
        return None;
    }
    match line.as_bytes().get(3) {
        None => Some((code, true, 3)),
        Some(b' ') => Some((code, true, 4)),
        Some(b'-') => Some((code, false, 4)),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_into_code_continuation_and_text() {
        assert_eq!(split_line("250 OK"), Some((250, true, 4)));
        assert_eq!(split_line("250-PIPELINING"), Some((250, false, 4)));
        assert_eq!(split_line("354"), Some((354, true, 3)));
        assert_eq!(split_line("220 "), Some((220, true, 4)));
    }

    #[test]
    fn lines_that_are_not_replies_are_refused() {
        for line in [
            "", "25", "abc OK", "250OK", "250+x", "099 x", "600 x", "２50 x",
        ] {
            assert_eq!(split_line(line), None, "{line:?}");
        }
    }

    #[test]
    fn enhanced_codes_are_read_from_the_first_line() {
        let reply = Reply {
            code: 550,
            lines: vec!["5.1.1 <bob@example.org>: user unknown".to_owned()],
        };
        assert_eq!(
            reply.enhanced(),
            Some(Enhanced {
                class: 5,
                subject: 1,
                detail: 1
            })
        );
        let wide = Reply {
            code: 535,
            lines: vec!["5.7.139 Authentication unsuccessful".to_owned()],
        };
        assert_eq!(
            wide.enhanced().map(|e| (e.subject, e.detail)),
            Some((7, 139))
        );
        let bare = Reply {
            code: 250,
            lines: vec!["2.0.0".to_owned()],
        };
        assert_eq!(bare.enhanced().map(|e| e.class), Some(2));
    }

    #[test]
    fn text_that_only_looks_like_an_enhanced_code_is_not_one() {
        for text in [
            "OK",
            "",
            "3.1.1 x",
            "5.1 x",
            "5.1.1.1 x",
            "5.1234.1 x",
            "5.-1.1 x",
            "a.b.c x",
            "10.1.1 x",
        ] {
            let reply = Reply {
                code: 550,
                lines: vec![text.to_owned()],
            };
            assert_eq!(reply.enhanced(), None, "{text:?}");
        }
    }

    #[test]
    fn display_quotes_every_line_and_clips_long_text() {
        let reply = Reply {
            code: 550,
            lines: vec!["5.7.1 first".to_owned(), "second".to_owned()],
        };
        assert_eq!(reply.to_string(), "550 5.7.1 first second");
        let long = Reply {
            code: 554,
            lines: vec!["x".repeat(1000)],
        };
        let shown = long.to_string();
        assert!(shown.starts_with("554 xxx"));
        assert!(shown.ends_with("..."));
        assert!(shown.len() < 320);
        let bare = Reply {
            code: 250,
            lines: vec![String::new()],
        };
        assert_eq!(bare.to_string(), "250");
    }
}
