//! The part of BER that LDAP uses (RFC 4511 section 5.1): definite lengths
//! and one-byte identifiers. A reader over bytes that never indexes, and the
//! writers for the few shapes a request has.

use std::fmt;
use std::io::{self, Read};

pub(crate) const BOOLEAN: u8 = 0x01;
pub(crate) const INTEGER: u8 = 0x02;
pub(crate) const OCTET_STRING: u8 = 0x04;
pub(crate) const ENUMERATED: u8 = 0x0a;
pub(crate) const SEQUENCE: u8 = 0x30;
pub(crate) const SET: u8 = 0x31;

/// The largest message read from a server. Entries with a few certificates
/// are kilobytes; the cap keeps a hostile length from eating memory.
const MAX_MESSAGE: usize = 8 * 1024 * 1024;

/// Bytes that are not the BER LDAP allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Malformed(pub(crate) &'static str);

impl fmt::Display for Malformed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "malformed LDAP message: {}", self.0)
    }
}

impl std::error::Error for Malformed {}

const TRUNCATED: Malformed = Malformed("it ends in the middle of a value");

/// One element: identifier octet, length, content.
pub(crate) fn element(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len().saturating_add(6));
    out.push(tag);
    push_length(&mut out, content.len());
    out.extend_from_slice(content);
    out
}

/// An element whose content is the concatenation of `parts`.
pub(crate) fn constructed(tag: u8, parts: &[Vec<u8>]) -> Vec<u8> {
    element(tag, &parts.concat())
}

fn push_length(out: &mut Vec<u8>, length: usize) {
    if length < 0x80 {
        let [low, ..] = length.to_le_bytes();
        out.push(low);
        return;
    }
    let bytes = length.to_be_bytes();
    let leading = bytes.iter().take_while(|byte| **byte == 0).count();
    let significant = bytes.get(leading..).unwrap_or_default();
    let [count, ..] = significant.len().to_le_bytes();
    out.push(0x80 | count);
    out.extend_from_slice(significant);
}

/// A non-negative INTEGER (or ENUMERATED, with its own `tag`): the fewest
/// octets, with a leading zero when the top bit would read as a sign.
pub(crate) fn integer(tag: u8, value: u32) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let leading = bytes
        .iter()
        .take_while(|byte| **byte == 0)
        .count()
        .min(bytes.len().saturating_sub(1));
    let significant = bytes.get(leading..).unwrap_or_default();
    let mut content = Vec::with_capacity(5);
    if significant.first().is_some_and(|byte| byte & 0x80 != 0) {
        content.push(0);
    }
    content.extend_from_slice(significant);
    element(tag, &content)
}

pub(crate) fn octet_string(value: &[u8]) -> Vec<u8> {
    element(OCTET_STRING, value)
}

pub(crate) fn boolean(value: bool) -> Vec<u8> {
    element(BOOLEAN, &[if value { 0xff } else { 0x00 }])
}

/// A reader over the elements that follow one another in some bytes.
pub(crate) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self(data)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The next element: its identifier and its content.
    pub(crate) fn element(&mut self) -> Result<(u8, &'a [u8]), Malformed> {
        let (&tag, rest) = self.0.split_first().ok_or(TRUNCATED)?;
        if tag & 0x1f == 0x1f {
            return Err(Malformed("identifiers of several octets are not used"));
        }
        let (&first, rest) = rest.split_first().ok_or(TRUNCATED)?;
        let (length, rest) = if first & 0x80 == 0 {
            (usize::from(first), rest)
        } else {
            let count = usize::from(first & 0x7f);
            if count == 0 {
                return Err(Malformed("an indefinite length"));
            }
            if count > 4 {
                return Err(Malformed("a length of more than four octets"));
            }
            let (octets, rest) = rest.split_at_checked(count).ok_or(TRUNCATED)?;
            let length = octets
                .iter()
                .fold(0_u32, |length, octet| length << 8 | u32::from(*octet));
            let length = usize::try_from(length).map_err(|_| TRUNCATED)?;
            (length, rest)
        };
        let (content, rest) = rest.split_at_checked(length).ok_or(TRUNCATED)?;
        self.0 = rest;
        Ok((tag, content))
    }

    /// The content of the next element, which must have identifier `tag`.
    pub(crate) fn expect(&mut self, tag: u8) -> Result<&'a [u8], Malformed> {
        let (found, content) = self.element()?;
        if found == tag {
            Ok(content)
        } else {
            Err(Malformed(
                "an element is not the kind the protocol puts here",
            ))
        }
    }

    pub(crate) fn integer(&mut self) -> Result<i64, Malformed> {
        integer_value(self.expect(INTEGER)?)
    }

    /// An ENUMERATED, as the unsigned number it is in every place LDAP uses
    /// one.
    pub(crate) fn enumerated(&mut self) -> Result<u32, Malformed> {
        let value = integer_value(self.expect(ENUMERATED)?)?;
        u32::try_from(value).map_err(|_| Malformed("a negative enumeration"))
    }

    pub(crate) fn octet_string(&mut self) -> Result<&'a [u8], Malformed> {
        self.expect(OCTET_STRING)
    }

    /// An OCTET STRING of text. LDAP strings are UTF-8; a server's stray
    /// byte is replaced rather than failing a whole search.
    pub(crate) fn text(&mut self) -> Result<String, Malformed> {
        Ok(String::from_utf8_lossy(self.octet_string()?).into_owned())
    }
}

fn integer_value(content: &[u8]) -> Result<i64, Malformed> {
    if content.is_empty() || content.len() > 8 {
        return Err(Malformed("a number that is empty or wider than 64 bits"));
    }
    let mut value: i64 = if content.first().is_some_and(|byte| byte & 0x80 != 0) {
        -1
    } else {
        0
    };
    for byte in content {
        value = value << 8 | i64::from(*byte);
    }
    Ok(value)
}

/// Reads one LDAPMessage from a connection, and returns what is inside its
/// outer SEQUENCE. It reads exactly the message's bytes and no further, so
/// that a STARTTLS upgrade finds nothing of the handshake already consumed.
pub(crate) fn read_message(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidData, message.to_owned());
    let mut head = [0_u8; 2];
    reader.read_exact(&mut head)?;
    let [tag, first] = head;
    if tag != SEQUENCE {
        return Err(invalid("an LDAP message is not a SEQUENCE"));
    }
    let length = if first & 0x80 == 0 {
        usize::from(first)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 {
            return Err(invalid("an LDAP message has an unusable length"));
        }
        let mut octets = [0_u8; 4];
        let target = octets.get_mut(..count).ok_or_else(|| invalid("length"))?;
        reader.read_exact(target)?;
        let length = target
            .iter()
            .fold(0_u32, |length, octet| length << 8 | u32::from(*octet));
        usize::try_from(length).map_err(|_| invalid("an LDAP message is too long"))?
    };
    if length > MAX_MESSAGE {
        return Err(invalid("an LDAP message is too long"));
    }
    let wanted = u64::try_from(length).map_err(|_| invalid("an LDAP message is too long"))?;
    let mut content = Vec::new();
    reader.take(wanted).read_to_end(&mut content)?;
    if content.len() == length {
        Ok(content)
    } else {
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_round_trip_through_short_and_long_forms() {
        for length in [0, 1, 127, 128, 255, 256, 65_535, 65_536, 70_000] {
            let content = vec![7_u8; length];
            let encoded = element(OCTET_STRING, &content);
            let mut reader = Reader::new(&encoded);
            assert_eq!(reader.octet_string().unwrap(), content.as_slice());
            assert!(reader.is_empty());
        }
        assert_eq!(&element(OCTET_STRING, &[0; 127])[..2], &[0x04, 0x7f]);
        assert_eq!(&element(OCTET_STRING, &[0; 128])[..3], &[0x04, 0x81, 0x80]);
        assert_eq!(
            &element(OCTET_STRING, &[0; 256])[..4],
            &[0x04, 0x82, 0x01, 0x00]
        );
    }

    #[test]
    fn integers_have_the_fewest_octets_and_no_false_sign() {
        assert_eq!(integer(INTEGER, 0), [0x02, 0x01, 0x00]);
        assert_eq!(integer(INTEGER, 3), [0x02, 0x01, 0x03]);
        assert_eq!(integer(INTEGER, 127), [0x02, 0x01, 0x7f]);
        assert_eq!(integer(INTEGER, 128), [0x02, 0x02, 0x00, 0x80]);
        assert_eq!(integer(ENUMERATED, 256), [0x0a, 0x02, 0x01, 0x00]);
        assert_eq!(
            integer(INTEGER, u32::MAX),
            [0x02, 0x05, 0x00, 0xff, 0xff, 0xff, 0xff]
        );
        for value in [0, 1, 127, 128, 255, 256, 65_535, 2_147_483_647, u32::MAX] {
            let encoded = integer(INTEGER, value);
            assert_eq!(Reader::new(&encoded).integer().unwrap(), i64::from(value));
        }
    }

    #[test]
    fn negative_integers_are_read_with_their_sign() {
        assert_eq!(Reader::new(&[0x02, 0x01, 0xff]).integer().unwrap(), -1);
        assert_eq!(
            Reader::new(&[0x02, 0x02, 0xff, 0x00]).integer().unwrap(),
            -256
        );
        assert!(Reader::new(&[0x0a, 0x01, 0xff]).enumerated().is_err());
    }

    #[test]
    fn what_ldap_does_not_allow_is_refused() {
        // Indefinite length.
        assert!(Reader::new(&[0x30, 0x80, 0x00, 0x00]).element().is_err());
        // More content than bytes.
        assert!(Reader::new(&[0x04, 0x05, 0x61]).element().is_err());
        // A length that stops short.
        assert!(Reader::new(&[0x04, 0x82, 0x01]).element().is_err());
        // A multi-octet identifier.
        assert!(Reader::new(&[0x1f, 0x81, 0x01, 0x00]).element().is_err());
        // Nothing at all.
        assert!(Reader::new(&[]).element().is_err());
        // A different kind of element than the one asked for.
        assert!(Reader::new(&[0x02, 0x01, 0x00]).octet_string().is_err());
        // Numbers wider than 64 bits.
        assert!(
            Reader::new(&[0x02, 0x09, 1, 0, 0, 0, 0, 0, 0, 0, 0])
                .integer()
                .is_err()
        );
    }

    #[test]
    fn a_message_is_read_without_touching_the_bytes_after_it() {
        let mut wire: &[u8] = &[0x30, 0x03, 0x02, 0x01, 0x05, 0xde, 0xad];
        let content = read_message(&mut wire).unwrap();
        assert_eq!(content, [0x02, 0x01, 0x05]);
        assert_eq!(wire, [0xde, 0xad]);
    }

    #[test]
    fn a_message_that_lies_about_its_size_is_refused_without_allocating_it() {
        let mut huge: &[u8] = &[0x30, 0x84, 0xff, 0xff, 0xff, 0xff, 0x01];
        let error = read_message(&mut huge).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        let mut cut: &[u8] = &[0x30, 0x10, 0x01];
        let error = read_message(&mut cut).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        let mut other: &[u8] = &[0x31, 0x00];
        assert_eq!(
            read_message(&mut other).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
