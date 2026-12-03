//! RFC 6376 wire header selection and SHA-256 canonicalization.

use std::ops::Range;

use sha2::{Digest, Sha256};

const CRLF: &[u8] = b"\r\n";

pub(crate) struct Header<'a> {
    pub(crate) name: &'a str,
    pub(crate) value: &'a [u8],
}

impl Header<'_> {
    pub(crate) fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
}

pub(crate) struct Message<'a> {
    pub(crate) headers: Vec<Header<'a>>,
    pub(crate) body: &'a [u8],
}

impl<'a> Message<'a> {
    pub(crate) fn parse(raw: &'a [u8]) -> Option<Self> {
        let mut headers = Vec::new();
        let mut rest = raw;
        while !rest.starts_with(CRLF) {
            let mut lines = rest.split_inclusive(|byte| *byte == b'\n');
            let first = lines.next()?;
            let mut length = first.len();
            for line in lines.take_while(|line| line.first().is_some_and(|byte| wsp(*byte))) {
                length += line.len();
            }
            let field = rest.get(..length)?.strip_suffix(CRLF)?;
            let colon = field.iter().position(|byte| *byte == b':')?;
            let name = field.get(..colon)?;
            let value = field.get(colon + 1..)?;
            if !valid_field_name(name) || !valid_field_value(value) {
                return None;
            }
            headers.push(Header {
                name: std::str::from_utf8(name).ok()?,
                value,
            });
            rest = rest.get(length..)?;
        }
        Some(Self {
            headers,
            body: rest.strip_prefix(CRLF)?,
        })
    }
}

pub(crate) fn valid_field_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name
            .iter()
            .all(|byte| byte.is_ascii_graphic() && *byte != b':')
}

fn valid_field_value(value: &[u8]) -> bool {
    let mut rest = value;
    while let Some(at) = rest
        .iter()
        .position(|byte| byte.is_ascii_control() && *byte != b'\t')
    {
        let Some(tail) = rest.get(at..).and_then(|tail| tail.strip_prefix(CRLF)) else {
            return false;
        };
        if !tail.first().is_some_and(|byte| wsp(*byte)) {
            return false;
        }
        rest = tail;
    }
    true
}

#[derive(Clone, Copy)]
pub(crate) enum Canonicalization {
    Simple,
    Relaxed,
}

impl Canonicalization {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "simple" => Some(Self::Simple),
            "relaxed" => Some(Self::Relaxed),
            _ => None,
        }
    }
}

/// For each h= entry, select the last unused instance with that name.
/// Missing entries count as oversigning. The signature under test cannot
/// select itself even when h= includes DKIM-Signature (RFC 6376 §5.4).
/// `signing` is the index of the signature field; `b` the byte range of its
/// b= value.
pub(crate) fn header_hash(
    fields: &[Header<'_>],
    signing: usize,
    signed: &[&str],
    canon: Canonicalization,
    b: Range<usize>,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    let mut used = vec![false; fields.len()];
    for name in signed {
        if let Some((field, used)) =
            fields
                .iter()
                .zip(&mut used)
                .enumerate()
                .rev()
                .find_map(|(index, (field, used))| {
                    (index != signing && !*used && field.is(name)).then_some((field, used))
                })
        {
            *used = true;
            header(&mut hash, field.name, field.value, &[], canon);
            hash.update(CRLF);
        }
    }
    if let Some(field) = fields.get(signing) {
        let before = field.value.get(..b.start).unwrap_or_default();
        let after = field.value.get(b.end..).unwrap_or_default();
        header(&mut hash, field.name, before, after, canon);
    }
    hash.finalize().into()
}

pub(crate) fn header(
    hash: &mut Sha256,
    name: &str,
    before: &[u8],
    after: &[u8],
    canon: Canonicalization,
) {
    match canon {
        Canonicalization::Simple => {
            hash.update(name);
            hash.update(b":");
            hash.update(before);
            hash.update(after);
        }
        Canonicalization::Relaxed => {
            hash.update(name.to_ascii_lowercase());
            hash.update(b":");
            let mut started = false;
            let mut pending_space = false;
            for byte in before.iter().chain(after).copied() {
                match byte {
                    b'\r' | b'\n' => {}
                    b' ' | b'\t' => pending_space = started,
                    _ => {
                        if pending_space {
                            hash.update(b" ");
                            pending_space = false;
                        }
                        hash.update([byte]);
                        started = true;
                    }
                }
            }
        }
    }
}

fn wsp(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

/// Hashes the canonical body without buffering it. Empty relaxed bodies
/// hash zero octets. Empty simple bodies hash one CRLF.
pub(crate) fn body_hash(
    body: &[u8],
    canon: Canonicalization,
    length: Option<u64>,
) -> Option<[u8; 32]> {
    if length == Some(0) {
        return Some(Sha256::digest([]).into());
    }
    let mut hash = BodyHash {
        inner: Sha256::new(),
        remaining: length,
    };
    let mut blanks = 0;
    let mut has_content = false;
    for raw in body.split_inclusive(|byte| *byte == b'\n') {
        let line = raw.strip_suffix(CRLF).unwrap_or(raw);
        if line.iter().any(|byte| matches!(byte, b'\r' | b'\n')) {
            return None;
        }
        let line = match canon {
            Canonicalization::Simple => line,
            Canonicalization::Relaxed => line.get(
                ..line
                    .iter()
                    .rposition(|byte| !wsp(*byte))
                    .map_or(0, |at| at + 1),
            )?,
        };
        if line.is_empty() {
            blanks += 1;
            continue;
        }
        has_content = true;
        for _ in 0..blanks {
            hash.write(CRLF);
            if hash.remaining == Some(0) {
                return Some(hash.inner.finalize().into());
            }
        }
        blanks = 0;
        match canon {
            Canonicalization::Simple => hash.write(line),
            Canonicalization::Relaxed => {
                let mut space = false;
                for (index, word) in line.split(|byte| wsp(*byte)).enumerate() {
                    if index != 0 {
                        space = true;
                    }
                    if !word.is_empty() {
                        if space {
                            hash.write(b" ");
                            space = false;
                        }
                        hash.write(word);
                        if hash.remaining == Some(0) {
                            return Some(hash.inner.finalize().into());
                        }
                    }
                }
            }
        }
        hash.write(CRLF);
        if hash.remaining == Some(0) {
            break;
        }
    }
    if !has_content && matches!(canon, Canonicalization::Simple) {
        hash.write(CRLF);
    }
    if hash.remaining.is_some_and(|remaining| remaining > 0) {
        return None;
    }
    Some(hash.inner.finalize().into())
}

struct BodyHash {
    inner: Sha256,
    remaining: Option<u64>,
}

impl BodyHash {
    fn write(&mut self, bytes: &[u8]) {
        if let Some(remaining) = &mut self.remaining {
            let size = usize::try_from(*remaining)
                .unwrap_or(usize::MAX)
                .min(bytes.len());
            if let Some(prefix) = bytes.get(..size) {
                self.inner.update(prefix);
                *remaining -= u64::try_from(size).unwrap_or_default();
            }
        } else {
            self.inner.update(bytes);
        }
    }
}
