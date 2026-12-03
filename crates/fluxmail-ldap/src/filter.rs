//! Search filters: the string form of RFC 4515 parsed into the encoding of
//! RFC 4511 section 4.5.1, and the escaping that lets a value a person typed
//! stand in a template without changing the filter's shape.

use std::fmt;

use crate::ber::{SEQUENCE, constructed, element, octet_string};

/// How deeply filters nest at most. A template is a few levels; the cap
/// keeps a filter a server sends in a referral from exhausting the stack.
const MAX_DEPTH: usize = 16;

/// A search filter. Values are the octets they are: nothing in one needs
/// escaping once it is parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Filter {
    And(Vec<Filter>),
    Or(Vec<Filter>),
    Not(Box<Filter>),
    /// `(attribute=value)`.
    Equals(String, Vec<u8>),
    /// `(attribute=initial*any*...*final)`.
    Substrings {
        attribute: String,
        initial: Option<Vec<u8>>,
        any: Vec<Vec<u8>>,
        last: Option<Vec<u8>>,
    },
    /// `(attribute>=value)`.
    AtLeast(String, Vec<u8>),
    /// `(attribute<=value)`.
    AtMost(String, Vec<u8>),
    /// `(attribute~=value)`.
    Approx(String, Vec<u8>),
    /// `(attribute=*)`.
    Present(String),
}

impl Filter {
    pub(crate) fn encode(&self) -> Vec<u8> {
        match self {
            Self::And(filters) => constructed(0xa0, &encoded(filters)),
            Self::Or(filters) => constructed(0xa1, &encoded(filters)),
            Self::Not(filter) => constructed(0xa2, &[filter.encode()]),
            Self::Equals(attribute, value) => comparison(0xa3, attribute, value),
            Self::Substrings {
                attribute,
                initial,
                any,
                last,
            } => {
                let mut parts = Vec::new();
                if let Some(initial) = initial {
                    parts.push(element(0x80, initial));
                }
                parts.extend(any.iter().map(|part| element(0x81, part)));
                if let Some(last) = last {
                    parts.push(element(0x82, last));
                }
                constructed(
                    0xa4,
                    &[
                        octet_string(attribute.as_bytes()),
                        constructed(SEQUENCE, &parts),
                    ],
                )
            }
            Self::AtLeast(attribute, value) => comparison(0xa5, attribute, value),
            Self::AtMost(attribute, value) => comparison(0xa6, attribute, value),
            Self::Present(attribute) => element(0x87, attribute.as_bytes()),
            Self::Approx(attribute, value) => comparison(0xa8, attribute, value),
        }
    }
}

fn encoded(filters: &[Filter]) -> Vec<Vec<u8>> {
    filters.iter().map(Filter::encode).collect()
}

fn comparison(tag: u8, attribute: &str, value: &[u8]) -> Vec<u8> {
    constructed(
        tag,
        &[octet_string(attribute.as_bytes()), octet_string(value)],
    )
}

/// Why a filter string is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Invalid(&'static str);

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// `value` as it stands in a filter: `\`, `*`, `(`, `)` and NUL as the
/// two-digit hexadecimal escapes of RFC 4515 section 3, so that it is
/// compared as it is.
pub(crate) fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\5c"),
            '*' => out.push_str("\\2a"),
            '(' => out.push_str("\\28"),
            ')' => out.push_str("\\29"),
            '\0' => out.push_str("\\00"),
            other => out.push(other),
        }
    }
    out
}

/// The filter a `template` makes for `value`: each `%s` becomes the escaped
/// value, and the result is parsed. The value has no unescaped character
/// that means anything in a filter, so it cannot end a comparison, open a
/// group or add a wildcard.
pub(crate) fn from_template(template: &str, value: &str) -> Result<Filter, Invalid> {
    parse(&template.replace("%s", &escape(value)))
}

/// Parses a filter of RFC 4515 (extensible matches are not supported).
pub(crate) fn parse(text: &str) -> Result<Filter, Invalid> {
    let mut parser = Parser {
        rest: text.as_bytes(),
    };
    let filter = parser.filter(0)?;
    if parser.rest.is_empty() {
        Ok(filter)
    } else {
        Err(Invalid("there is text after the filter"))
    }
}

struct Parser<'a> {
    rest: &'a [u8],
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.rest.first().copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let (&first, rest) = self.rest.split_first()?;
        self.rest = rest;
        Some(first)
    }

    fn expect(&mut self, wanted: u8, reason: &'static str) -> Result<(), Invalid> {
        if self.bump() == Some(wanted) {
            Ok(())
        } else {
            Err(Invalid(reason))
        }
    }

    fn filter(&mut self, depth: usize) -> Result<Filter, Invalid> {
        if depth > MAX_DEPTH {
            return Err(Invalid("the filter nests too deeply"));
        }
        self.expect(b'(', "a filter does not start with (")?;
        let filter = match self.peek() {
            Some(b'&') => {
                self.bump();
                Filter::And(self.list(depth)?)
            }
            Some(b'|') => {
                self.bump();
                Filter::Or(self.list(depth)?)
            }
            Some(b'!') => {
                self.bump();
                Filter::Not(Box::new(self.filter(depth.saturating_add(1))?))
            }
            _ => self.item()?,
        };
        self.expect(b')', "a filter is not closed by )")?;
        Ok(filter)
    }

    fn list(&mut self, depth: usize) -> Result<Vec<Filter>, Invalid> {
        let mut filters = Vec::new();
        while self.peek() == Some(b'(') {
            filters.push(self.filter(depth.saturating_add(1))?);
        }
        if filters.is_empty() {
            return Err(Invalid("a filter list is empty"));
        }
        Ok(filters)
    }

    fn item(&mut self) -> Result<Filter, Invalid> {
        let length = self
            .rest
            .iter()
            .take_while(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b';' | b'_')
            })
            .count();
        let (name, rest) = self.rest.split_at(length);
        self.rest = rest;
        if !name.first().is_some_and(u8::is_ascii_alphanumeric) {
            return Err(Invalid("a filter item has no attribute"));
        }
        let attribute = String::from_utf8_lossy(name).into_owned();
        let operator = match self.bump() {
            Some(b'=') => b'=',
            Some(other @ (b'~' | b'>' | b'<')) => {
                self.expect(b'=', "a comparison operator is not followed by =")?;
                other
            }
            _ => return Err(Invalid("a filter item has no operator")),
        };
        let mut pieces = self.value()?;
        if operator != b'=' {
            let value = match (pieces.pop(), pieces.is_empty()) {
                (Some(value), true) => value,
                _ => return Err(Invalid("a comparison other than = has a wildcard")),
            };
            return Ok(match operator {
                b'~' => Filter::Approx(attribute, value),
                b'>' => Filter::AtLeast(attribute, value),
                _ => Filter::AtMost(attribute, value),
            });
        }
        let [first, .., last] = pieces.as_slice() else {
            return match pieces.pop() {
                Some(value) => Ok(Filter::Equals(attribute, value)),
                None => Err(Invalid("a filter item has no value")),
            };
        };
        let (initial, last) = (
            Some(first.clone()).filter(|part| !part.is_empty()),
            Some(last.clone()).filter(|part| !part.is_empty()),
        );
        let any: Vec<Vec<u8>> = pieces
            .get(1..pieces.len().saturating_sub(1))
            .unwrap_or_default()
            .iter()
            .filter(|part| !part.is_empty())
            .cloned()
            .collect();
        if initial.is_none() && last.is_none() && any.is_empty() {
            return if pieces.len() == 2 {
                Ok(Filter::Present(attribute))
            } else {
                Err(Invalid("a substring filter has nothing but wildcards"))
            };
        }
        Ok(Filter::Substrings {
            attribute,
            initial,
            any,
            last,
        })
    }

    /// The value up to the closing `)`, split at its wildcards, with the
    /// `\XX` escapes decoded.
    fn value(&mut self) -> Result<Vec<Vec<u8>>, Invalid> {
        let mut pieces = vec![Vec::new()];
        loop {
            let current = match self.peek() {
                None => return Err(Invalid("a filter is not closed by )")),
                Some(b')') => return Ok(pieces),
                Some(_) => self.bump(),
            };
            match current {
                Some(b'*') => pieces.push(Vec::new()),
                Some(b'(') => return Err(Invalid("a value holds an unescaped (")),
                Some(b'\\') => {
                    let high = self.bump().and_then(hex);
                    let low = self.bump().and_then(hex);
                    let (Some(high), Some(low)) = (high, low) else {
                        return Err(Invalid("a \\ is not followed by two hexadecimal digits"));
                    };
                    if let Some(piece) = pieces.last_mut() {
                        piece.push(high << 4 | low);
                    }
                }
                Some(byte) => {
                    if let Some(piece) = pieces.last_mut() {
                        piece.push(byte);
                    }
                }
                None => return Err(Invalid("a filter is not closed by )")),
            }
        }
    }
}

fn hex(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn equals(attribute: &str, value: &str) -> Filter {
        Filter::Equals(attribute.to_owned(), value.as_bytes().to_vec())
    }

    #[test]
    fn a_value_cannot_change_the_shape_of_the_filter_around_it() {
        assert_eq!(escape("a*b(c)\\d\0"), "a\\2ab\\28c\\29\\5cd\\00");
        let hostile = "x)(uid=*))(|(cn=*";
        assert_eq!(
            from_template("(|(mail=%s)(uid=%s))", hostile).unwrap(),
            Filter::Or(vec![equals("mail", hostile), equals("uid", hostile)])
        );
        // Only the template's own wildcards are wildcards.
        assert_eq!(
            from_template("(cn=*%s*)", "a*").unwrap(),
            Filter::Substrings {
                attribute: "cn".to_owned(),
                initial: None,
                any: vec![b"a*".to_vec()],
                last: None,
            }
        );
    }

    #[test]
    fn every_shape_of_rfc_4515_parses_and_encodes() {
        let filter =
            parse("(&(objectClass=person)(!(cn=Al*ce*))(mail=*)(age>=18)(age<=60)(sn~=smith))")
                .unwrap();
        assert_eq!(
            filter,
            Filter::And(vec![
                equals("objectClass", "person"),
                Filter::Not(Box::new(Filter::Substrings {
                    attribute: "cn".to_owned(),
                    initial: Some(b"Al".to_vec()),
                    any: vec![b"ce".to_vec()],
                    last: None,
                })),
                Filter::Present("mail".to_owned()),
                Filter::AtLeast("age".to_owned(), b"18".to_vec()),
                Filter::AtMost("age".to_owned(), b"60".to_vec()),
                Filter::Approx("sn".to_owned(), b"smith".to_vec()),
            ])
        );
        #[rustfmt::skip]
        let expected = [
            0xa2, 0x10,
                0xa4, 0x0e,
                    0x04, 0x02, b'c', b'n',
                    0x30, 0x08,
                        0x80, 0x02, b'A', b'l',
                        0x82, 0x02, b'c', b'e',
        ];
        assert_eq!(parse("(!(cn=Al*ce))").unwrap().encode(), expected);
        assert_eq!(
            Filter::Present("mail".to_owned()).encode(),
            [0x87, 0x04, b'm', b'a', b'i', b'l']
        );
        assert_eq!(
            parse("(cn=\\c3\\a4*)").unwrap(),
            Filter::Substrings {
                attribute: "cn".to_owned(),
                initial: Some(vec![0xc3, 0xa4]),
                any: vec![],
                last: None,
            }
        );
    }

    #[test]
    fn text_that_is_not_one_filter_is_refused() {
        for text in [
            "",
            "cn=a",
            "(cn=a",
            "(cn=a))",
            "(cn=a)(cn=b)",
            "(&)",
            "(=a)",
            "(cn)",
            "(cn=a(b)",
            "(cn=\\4)",
            "(cn=\\zz)",
            "(cn=**)",
            "(age>=1*)",
            "(cn:dn:=a)",
            "(!(cn=a)(cn=b))",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
        let deep = format!("{}(cn=a){}", "(!".repeat(40), ")".repeat(40));
        assert!(parse(&deep).is_err());
    }
}
