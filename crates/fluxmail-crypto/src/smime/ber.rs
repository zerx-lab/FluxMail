//! BER to DER for received CMS structures.
//!
//! RFC 5652 allows BER, and software that streams a message writes it: with
//! indefinite lengths, and with the content cut into the segments of a
//! constructed OCTET STRING. The `der` crate reads DER only. What differs in
//! practice is put right here, and nothing else: values are copied as they
//! are, so a certificate inside keeps the bytes its issuer signed.

use std::borrow::Cow;

use fluxmail_engine::CryptoError;

/// The longest structure read, which is also the longest the `der` crate
/// reads.
const MAX_LENGTH: usize = 0x0FFF_FFFF;

/// How deep elements may nest. CMS around a certificate stays below 20.
const MAX_DEPTH: u8 = 32;

/// How many elements a structure may have: a large message in small
/// segments, or a long revocation list, stays well below.
const MAX_ELEMENTS: usize = 1_000_000;

const OBJECT_IDENTIFIER: u8 = 0x06;
const OCTET_STRING: u8 = 0x04;
const SEQUENCE: u8 = 0x30;
/// Set in the identifier of an element that holds other elements.
const CONSTRUCTED: u8 = 0x20;
/// `[0]`, primitive.
const CONTEXT_0: u8 = 0x80;

/// `data`, one BER element, as DER: every length definite and as short as it
/// can be, every OCTET STRING in one piece. Borrowed when it is that already.
pub(crate) fn to_der(data: &[u8]) -> Result<Cow<'_, [u8]>, CryptoError> {
    if data.len() > MAX_LENGTH {
        return Err(malformed("the structure is too long"));
    }
    let mut reader = Reader {
        rest: data,
        elements: 0,
        changed: false,
    };
    let root = reader.element(MAX_DEPTH)?;
    if !reader.rest.is_empty() {
        return Err(malformed("there is data after the structure"));
    }
    if !reader.changed {
        return Ok(Cow::Borrowed(data));
    }
    let mut out = Vec::with_capacity(data.len());
    root.write(&mut out);
    Ok(Cow::Owned(out))
}

fn malformed(what: &str) -> CryptoError {
    CryptoError::Malformed(what.into())
}

struct Element<'a> {
    /// The first identifier octet.
    tag: u8,
    /// The other identifier octets, of a tag number above 30.
    more_tag: &'a [u8],
    /// The length of the content once written.
    length: usize,
    content: Content<'a>,
}

enum Content<'a> {
    Bytes(&'a [u8]),
    /// The segments of a string that was constructed.
    Segments(Vec<&'a [u8]>),
    Elements(Vec<Element<'a>>),
}

impl<'a> Element<'a> {
    fn written_length(&self) -> usize {
        1_usize
            .saturating_add(self.more_tag.len())
            .saturating_add(length_octets(self.length))
            .saturating_add(self.length)
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.push(self.tag);
        out.extend_from_slice(self.more_tag);
        write_length(self.length, out);
        match &self.content {
            Content::Bytes(bytes) => out.extend_from_slice(bytes),
            Content::Segments(segments) => {
                for segment in segments {
                    out.extend_from_slice(segment);
                }
            }
            Content::Elements(elements) => {
                for element in elements {
                    element.write(out);
                }
            }
        }
    }

    /// The string under the primitive `tag` whose segments are `parts`;
    /// `None` when one of them is not an OCTET STRING.
    fn joined(tag: u8, parts: &[Element<'a>]) -> Option<Self> {
        let mut segments = Vec::with_capacity(parts.len());
        let mut length = 0_usize;
        for part in parts {
            if part.tag != OCTET_STRING {
                return None;
            }
            match &part.content {
                Content::Bytes(bytes) => segments.push(*bytes),
                Content::Segments(inner) => segments.extend_from_slice(inner),
                Content::Elements(_) => return None,
            }
            length = length.saturating_add(part.length);
        }
        Some(Self {
            tag,
            more_tag: &[],
            length,
            content: Content::Segments(segments),
        })
    }
}

struct Reader<'a> {
    rest: &'a [u8],
    elements: usize,
    /// Something read is not DER.
    changed: bool,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], CryptoError> {
        let (taken, rest) = self
            .rest
            .split_at_checked(count)
            .ok_or_else(|| malformed("the structure is cut short"))?;
        self.rest = rest;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8, CryptoError> {
        let (first, rest) = self
            .rest
            .split_first()
            .ok_or_else(|| malformed("the structure is cut short"))?;
        self.rest = rest;
        Ok(*first)
    }

    /// The octets after the first of a tag number above 30: all but the last
    /// have their top bit set.
    fn long_tag(&mut self) -> Result<&'a [u8], CryptoError> {
        let count = self
            .rest
            .iter()
            .position(|byte| byte & 0x80 == 0)
            .ok_or_else(|| malformed("the structure is cut short"))?;
        self.take(count.saturating_add(1))
    }

    /// A length; `None` when it is indefinite.
    fn length(&mut self) -> Result<Option<usize>, CryptoError> {
        let first = self.byte()?;
        if first < 0x80 {
            return Ok(Some(usize::from(first)));
        }
        if first == 0x80 {
            self.changed = true;
            return Ok(None);
        }
        let octets = self.take(usize::from(first & 0x7F))?;
        let mut length = 0_usize;
        for octet in octets {
            if length > MAX_LENGTH >> 8 {
                return Err(malformed("an element is too long"));
            }
            length = (length << 8) | usize::from(*octet);
        }
        if octets.len().saturating_add(1) != length_octets(length) {
            self.changed = true;
        }
        Ok(Some(length))
    }

    /// The next element, in which others nest at most `depth` deep.
    fn element(&mut self, depth: u8) -> Result<Element<'a>, CryptoError> {
        self.elements = self.elements.saturating_add(1);
        if self.elements > MAX_ELEMENTS {
            return Err(malformed("the structure has too many elements"));
        }
        let tag = self.byte()?;
        let more_tag = if tag & 0x1F == 0x1F {
            self.long_tag()?
        } else {
            &[]
        };
        let length = self.length()?;
        if tag & CONSTRUCTED == 0 {
            let length =
                length.ok_or_else(|| malformed("a primitive element has no definite length"))?;
            return Ok(Element {
                tag,
                more_tag,
                length,
                content: Content::Bytes(self.take(length)?),
            });
        }
        let depth = depth
            .checked_sub(1)
            .ok_or_else(|| malformed("the structure is nested too deeply"))?;
        let mut elements = Vec::new();
        match length {
            Some(length) => {
                let content = self.take(length)?;
                let after = std::mem::replace(&mut self.rest, content);
                while !self.rest.is_empty() {
                    elements.push(self.element(depth)?);
                }
                self.rest = after;
            }
            None => loop {
                if let Some(rest) = self.rest.strip_prefix(&[0, 0]) {
                    self.rest = rest;
                    break;
                }
                elements.push(self.element(depth)?);
            },
        }
        if tag == OCTET_STRING | CONSTRUCTED {
            self.changed = true;
            return Element::joined(OCTET_STRING, &elements)
                .ok_or_else(|| malformed("a segment of an OCTET STRING is not one"));
        }
        if tag == SEQUENCE {
            self.join_encrypted_content(&mut elements);
        }
        Ok(Element {
            tag,
            more_tag,
            length: elements
                .iter()
                .map(Element::written_length)
                .fold(0, usize::saturating_add),
            content: Content::Elements(elements),
        })
    }

    /// Joins the content of an `EncryptedContentInfo` (RFC 5652 section 6.1):
    /// its `[0]` stands for the OCTET STRING tag, so segments under it are
    /// told from the explicit `[0]` of other structures only by what comes
    /// before it, a content type and an algorithm.
    fn join_encrypted_content(&mut self, elements: &mut [Element<'a>]) {
        if let [kind, algorithm, content] = elements
            && kind.tag == OBJECT_IDENTIFIER
            && algorithm.tag == SEQUENCE
            && content.tag == CONTEXT_0 | CONSTRUCTED
            && let Content::Elements(parts) = &content.content
            && let Some(joined) = Element::joined(CONTEXT_0, parts)
        {
            *content = joined;
            self.changed = true;
        }
    }
}

/// How many octets the DER of `length` takes.
fn length_octets(length: usize) -> usize {
    if length < 0x80 {
        return 1;
    }
    length
        .to_be_bytes()
        .iter()
        .skip_while(|octet| **octet == 0)
        .count()
        .saturating_add(1)
}

fn write_length(length: usize, out: &mut Vec<u8>) {
    match u8::try_from(length) {
        Ok(short) if short < 0x80 => out.push(short),
        _ => {
            let octets = length.to_be_bytes();
            let significant = octets.iter().skip_while(|octet| **octet == 0);
            // The first octet is 0x80 plus the number of those that follow.
            out.push(
                significant
                    .clone()
                    .fold(0x80, |count: u8, _| count.saturating_add(1)),
            );
            out.extend(significant);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn der(data: &[u8]) -> Vec<u8> {
        to_der(data).unwrap().into_owned()
    }

    #[test]
    fn der_is_left_alone() {
        let data = [0x30, 0x06, 0x04, 0x01, 0xAA, 0x02, 0x01, 0x05];
        assert!(matches!(to_der(&data), Ok(Cow::Borrowed(same)) if same == data));
    }

    #[test]
    fn indefinite_lengths_and_segments_become_definite() {
        // SEQUENCE { OCTET STRING { AA, { BB CC } }, INTEGER 5 }, all
        // indefinite, a segment itself in segments.
        let data = [
            0x30, 0x80, 0x24, 0x80, 0x04, 0x01, 0xAA, 0x24, 0x80, 0x04, 0x02, 0xBB, 0xCC, 0x00,
            0x00, 0x00, 0x00, 0x02, 0x01, 0x05, 0x00, 0x00,
        ];
        assert_eq!(
            der(&data),
            [0x30, 0x08, 0x04, 0x03, 0xAA, 0xBB, 0xCC, 0x02, 0x01, 0x05]
        );
    }

    #[test]
    fn a_length_longer_than_needed_is_shortened() {
        assert_eq!(der(&[0x04, 0x82, 0x00, 0x01, 0xAA]), [0x04, 0x01, 0xAA]);
    }

    #[test]
    fn a_long_joined_string_gets_a_long_length() {
        let mut data = vec![0x24, 0x80];
        for _ in 0..3 {
            data.extend_from_slice(&[0x04, 0x64]);
            data.extend_from_slice(&[7; 100]);
        }
        data.extend_from_slice(&[0, 0]);
        let mut expected = vec![0x04, 0x82, 0x01, 0x2C];
        expected.extend_from_slice(&[7; 300]);
        assert_eq!(der(&data), expected);
    }

    #[test]
    fn only_the_content_after_an_algorithm_is_joined_under_its_tag() {
        // SEQUENCE { OID, SEQUENCE {}, [0] { OCTET STRING } }: encrypted
        // content. Without the algorithm the [0] is explicit and stays.
        let encrypted = [
            0x30, 0x80, 0x06, 0x01, 0x2A, 0x30, 0x00, 0xA0, 0x80, 0x04, 0x01, 0xAA, 0x00, 0x00,
            0x00, 0x00,
        ];
        assert_eq!(
            der(&encrypted),
            [0x30, 0x08, 0x06, 0x01, 0x2A, 0x30, 0x00, 0x80, 0x01, 0xAA]
        );
        let explicit = [
            0x30, 0x80, 0x06, 0x01, 0x2A, 0xA0, 0x80, 0x04, 0x01, 0xAA, 0x00, 0x00, 0x00, 0x00,
        ];
        assert_eq!(
            der(&explicit),
            [0x30, 0x08, 0x06, 0x01, 0x2A, 0xA0, 0x03, 0x04, 0x01, 0xAA]
        );
    }

    #[test]
    fn hostile_structures_are_refused() {
        let deep = [0x30, 0x80].repeat(100_000);
        let cut = [0x30, 0x80, 0x04, 0x01, 0xAA];
        let huge = [0x04, 0x84, 0xFF, 0xFF, 0xFF, 0xFF];
        let trailing = [0x04, 0x01, 0xAA, 0x00];
        let foreign_segment = [0x24, 0x80, 0x02, 0x01, 0x05, 0x00, 0x00];
        let endless_primitive = [0x04, 0x80, 0x00, 0x00];
        for data in [
            &deep[..],
            &cut,
            &huge,
            &trailing,
            &foreign_segment,
            &endless_primitive,
            &[],
        ] {
            assert!(matches!(to_der(data), Err(CryptoError::Malformed(_))));
        }
        let many = [
            vec![0x30, 0x84, 0x00, 0x1E, 0x84, 0x82],
            [0x05, 0x00].repeat(1_000_001),
        ]
        .concat();
        assert!(matches!(to_der(&many), Err(CryptoError::Malformed(_))));
    }
}
