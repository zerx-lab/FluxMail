//! The little MIME the protection layers need: splitting an entity into
//! headers and body, reading `Content-Type`, cutting a multipart body into
//! its raw parts, canonical line endings and the transfer encodings.
//!
//! Signatures are over exact bytes, so parts are handled as byte slices and
//! never parsed into structures that would normalise them.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rand::RngCore;

/// A header field: name lowercased, value unfolded and trimmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Header {
    pub name: String,
    pub value: String,
}

/// An entity cut at its first empty line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Entity<'a> {
    /// The header lines, without the empty line.
    pub head: &'a [u8],
    /// Everything after the empty line.
    pub body: &'a [u8],
}

impl<'a> Entity<'a> {
    /// Cuts `raw` at the first empty line (CRLF or bare LF). An entity
    /// without one is all headers.
    pub fn split(raw: &'a [u8]) -> Self {
        // An entity that starts with the empty line has no headers.
        if let Some(body) = raw
            .strip_prefix(b"\r\n")
            .or_else(|| raw.strip_prefix(b"\n"))
        {
            return Self { head: &[], body };
        }
        let mut start = 0;
        while let Some(rest) = raw.get(start..) {
            let Some(offset) = rest.iter().position(|&byte| byte == b'\n') else {
                break;
            };
            let next = start.saturating_add(offset).saturating_add(1);
            let after = raw.get(next..).unwrap_or_default();
            let body = after
                .strip_prefix(b"\r\n")
                .or_else(|| after.strip_prefix(b"\n"));
            if let Some(body) = body {
                return Self {
                    head: raw.get(..next).unwrap_or_default(),
                    body,
                };
            }
            start = next;
        }
        Self {
            head: raw,
            body: &[],
        }
    }

    /// The header fields, folded lines joined.
    pub fn headers(&self) -> Vec<Header> {
        let text = String::from_utf8_lossy(self.head);
        let mut fields: Vec<Header> = Vec::new();
        for line in text.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.starts_with([' ', '\t']) {
                if let Some(last) = fields.last_mut() {
                    last.value.push(' ');
                    last.value.push_str(line.trim());
                }
            } else if let Some((name, value)) = line.split_once(':') {
                fields.push(Header {
                    name: name.trim().to_ascii_lowercase(),
                    value: value.trim().to_owned(),
                });
            }
        }
        fields
    }

    /// The value of the first header named `name` (lowercase).
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers()
            .into_iter()
            .find(|header| header.name == name)
            .map(|header| header.value)
    }

    /// The entity's `Content-Type`; `text/plain` when it has none.
    pub fn content_type(&self) -> ContentType {
        self.header("content-type")
            .map(|value| ContentType::parse(&value))
            .unwrap_or_default()
    }
}

/// A parsed `Content-Type` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContentType {
    /// `type/subtype`, lowercase.
    pub essence: String,
    params: Vec<(String, String)>,
}

impl Default for ContentType {
    fn default() -> Self {
        Self {
            essence: "text/plain".to_owned(),
            params: Vec::new(),
        }
    }
}

impl ContentType {
    pub fn parse(value: &str) -> Self {
        let mut parts = split_params(value).into_iter();
        let essence = parts
            .next()
            .map(|part| part.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let params = parts
            .filter_map(|part| {
                let (name, value) = part.split_once('=')?;
                Some((name.trim().to_ascii_lowercase(), unquote(value.trim())))
            })
            .collect();
        Self { essence, params }
    }

    /// A parameter's value, name in lowercase.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Splits on `;` outside quoted strings.
fn split_params(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut start = 0;
    for (index, ch) in value.char_indices() {
        match ch {
            '\\' if quoted && !escaped => {
                escaped = true;
                continue;
            }
            '"' if !escaped => quoted = !quoted,
            ';' if !quoted => {
                parts.push(value.get(start..index).unwrap_or_default());
                start = index.saturating_add(1);
            }
            _ => {}
        }
        escaped = false;
    }
    parts.push(value.get(start..).unwrap_or_default());
    parts
}

fn unquote(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"') else {
        return value.to_owned();
    };
    let mut out = String::with_capacity(inner.len());
    let mut escaped = false;
    for ch in inner.chars() {
        match ch {
            '\\' if !escaped => escaped = true,
            '"' if !escaped => break,
            _ => {
                out.push(ch);
                escaped = false;
            }
        }
    }
    out
}

/// The raw bytes of each part of a multipart `body`, in order. A part is
/// what lies between two delimiter lines, without the line break that
/// belongs to the following delimiter; its own headers are included.
pub(crate) fn multipart_parts<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let delimiter = format!("--{boundary}");
    let mut parts = Vec::new();
    // The start of the part being read, once the opening delimiter is seen.
    let mut open: Option<usize> = None;
    let mut line_start = 0;
    while line_start <= body.len() {
        let rest = body.get(line_start..).unwrap_or_default();
        let (line, next) = match rest.iter().position(|&byte| byte == b'\n') {
            Some(offset) => (
                rest.get(..offset).unwrap_or_default(),
                line_start.saturating_add(offset).saturating_add(1),
            ),
            None => (rest, body.len().saturating_add(1)),
        };
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(kind) = delimiter_kind(line, delimiter.as_bytes()) {
            if let Some(start) = open.take() {
                let mut end = line_start;
                if end > start {
                    end = end.saturating_sub(1);
                    if end > start && body.get(end.saturating_sub(1)) == Some(&b'\r') {
                        end = end.saturating_sub(1);
                    }
                }
                parts.push(body.get(start..end).unwrap_or_default());
            }
            match kind {
                Delimiter::Next => open = Some(next.min(body.len())),
                Delimiter::Close => break,
            }
        }
        line_start = next;
    }
    // A last part without the closing delimiter is one all the same, as mail
    // parsers read it: what shows must be what was judged.
    if let Some(last) = open.and_then(|start| body.get(start..))
        && !last.is_empty()
    {
        parts.push(last);
    }
    parts
}

enum Delimiter {
    Next,
    Close,
}

fn delimiter_kind(line: &[u8], delimiter: &[u8]) -> Option<Delimiter> {
    let rest = line.strip_prefix(delimiter)?;
    if let Some(after) = rest.strip_prefix(b"--") {
        return after
            .iter()
            .all(|byte| matches!(byte, b' ' | b'\t'))
            .then_some(Delimiter::Close);
    }
    rest.iter()
        .all(|byte| matches!(byte, b' ' | b'\t'))
        .then_some(Delimiter::Next)
}

/// Canonical form for signing and encrypting: CRLF line endings, no
/// trailing spaces or tabs on any line (RFC 3156 section 3).
pub(crate) fn canonicalize(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len().saturating_add(data.len() / 32));
    let mut pending_space: Vec<u8> = Vec::new();
    let mut iter = data.iter().copied().peekable();
    while let Some(byte) = iter.next() {
        match byte {
            b' ' | b'\t' => pending_space.push(byte),
            b'\r' if iter.peek() == Some(&b'\n') => {}
            b'\r' | b'\n' => {
                pending_space.clear();
                out.extend_from_slice(b"\r\n");
            }
            _ => {
                out.append(&mut pending_space);
                out.push(byte);
            }
        }
    }
    out.append(&mut pending_space);
    out
}

/// CRLF line endings only; the line contents stay as they are.
pub(crate) fn crlf(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len().saturating_add(data.len() / 32));
    let mut iter = data.iter().copied().peekable();
    while let Some(byte) = iter.next() {
        match byte {
            b'\r' if iter.peek() == Some(&b'\n') => {}
            b'\r' | b'\n' => out.extend_from_slice(b"\r\n"),
            _ => out.push(byte),
        }
    }
    out
}

/// Decodes a body by its `Content-Transfer-Encoding`; unknown encodings are
/// taken as identity.
pub(crate) fn decode_transfer(body: &[u8], encoding: Option<&str>) -> Vec<u8> {
    match encoding
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("base64") => {
            let compact: Vec<u8> = body
                .iter()
                .copied()
                .filter(|byte| !byte.is_ascii_whitespace())
                .collect();
            STANDARD
                .decode(&compact)
                .or_else(|_| {
                    base64::engine::general_purpose::STANDARD_NO_PAD.decode(
                        compact
                            .iter()
                            .copied()
                            .filter(|&byte| byte != b'=')
                            .collect::<Vec<u8>>(),
                    )
                })
                .unwrap_or_default()
        }
        Some("quoted-printable") => decode_quoted_printable(body),
        _ => body.to_vec(),
    }
}

fn decode_quoted_printable(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut index = 0;
    while let Some(&byte) = body.get(index) {
        index = index.saturating_add(1);
        if byte != b'=' {
            out.push(byte);
            continue;
        }
        let hi = body.get(index).copied();
        let lo = body.get(index.saturating_add(1)).copied();
        match (hi, lo) {
            // A soft line break.
            (Some(b'\r'), Some(b'\n')) => index = index.saturating_add(2),
            (Some(b'\n'), _) => index = index.saturating_add(1),
            (Some(hi), Some(lo)) => match (hex_value(hi), hex_value(lo)) {
                (Some(hi), Some(lo)) => {
                    out.push(hi.wrapping_mul(16).wrapping_add(lo));
                    index = index.saturating_add(2);
                }
                _ => out.push(b'='),
            },
            _ => out.push(b'='),
        }
    }
    out
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte.wrapping_sub(b'0')),
        b'a'..=b'f' => Some(byte.wrapping_sub(b'a').wrapping_add(10)),
        b'A'..=b'F' => Some(byte.wrapping_sub(b'A').wrapping_add(10)),
        _ => None,
    }
}

/// Quoted-printable (RFC 2045 section 6.7) of `data`: lines of at most 76
/// characters, joined by soft breaks, hard line breaks kept as CRLF, and the
/// whitespace that ends a line encoded so a relay cannot strip it.
pub(crate) fn encode_quoted_printable(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().saturating_add(data.len() / 8));
    let mut width = 0usize;
    let mut bytes = data.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        let ends_line = matches!(bytes.peek(), None | Some(b'\r' | b'\n'));
        if byte == b'\r' && bytes.peek() == Some(&b'\n') {
            bytes.next();
            out.push_str("\r\n");
            width = 0;
            continue;
        }
        if byte == b'\n' {
            out.push_str("\r\n");
            width = 0;
            continue;
        }
        let literal = matches!(byte, b'!'..=b'<' | b'>'..=b'~')
            || (matches!(byte, b' ' | b'\t') && !ends_line);
        let size = if literal { 1 } else { 3 };
        // 75 characters and the `=` of a soft break make 76.
        if width.saturating_add(size) > 75 {
            out.push_str("=\r\n");
            width = 0;
        }
        if literal {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("={byte:02X}"));
        }
        width = width.saturating_add(size);
    }
    out
}

/// Base64 in lines of 76 characters, each ended by CRLF.
pub(crate) fn base64_lines(data: &[u8]) -> String {
    let encoded = STANDARD.encode(data);
    let mut out = String::with_capacity(encoded.len().saturating_add(encoded.len() / 38));
    let mut rest = encoded.as_str();
    while !rest.is_empty() {
        let (line, tail) = rest.split_at_checked(76).unwrap_or((rest, ""));
        out.push_str(line);
        out.push_str("\r\n");
        rest = tail;
    }
    out
}

/// A multipart boundary that occurs nowhere in `content`.
pub(crate) fn boundary(content: &[&[u8]]) -> String {
    let mut rng = rand::rngs::OsRng;
    loop {
        let mut bytes = [0u8; 18];
        rng.fill_bytes(&mut bytes);
        let candidate = format!(
            "=-{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
        );
        let needle = candidate.as_bytes();
        let used = content.iter().any(|haystack| {
            haystack
                .windows(needle.len())
                .any(|window| window == needle)
        });
        if !used {
            return candidate;
        }
    }
}

/// Whether `data` has bytes outside 7-bit ASCII.
pub(crate) fn has_8bit(data: &[u8]) -> bool {
    !data.is_ascii()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_at_the_first_empty_line_with_either_line_ending() {
        let crlf = Entity::split(b"A: 1\r\nB: 2\r\n\r\nbody\r\n\r\nmore");
        assert_eq!(crlf.head, b"A: 1\r\nB: 2\r\n");
        assert_eq!(crlf.body, b"body\r\n\r\nmore");
        let lf = Entity::split(b"A: 1\n\nbody");
        assert_eq!(lf.head, b"A: 1\n");
        assert_eq!(lf.body, b"body");
        let headless = Entity::split(b"\r\nbody");
        assert!(headless.head.is_empty());
        assert_eq!(headless.body, b"body");
        let bodiless = Entity::split(b"A: 1\r\n");
        assert_eq!(bodiless.head, b"A: 1\r\n");
        assert!(bodiless.body.is_empty());
    }

    #[test]
    fn unfolds_headers_and_reads_content_type_parameters() {
        let raw = b"Content-Type: multipart/signed;\r\n protocol=\"application/pgp-signature\";\r\n\tboundary=\"a;b\\\"c\"; micalg=pgp-sha256\r\nX: y\r\n\r\n";
        let entity = Entity::split(raw);
        let ct = entity.content_type();
        assert_eq!(ct.essence, "multipart/signed");
        assert_eq!(ct.param("protocol"), Some("application/pgp-signature"));
        assert_eq!(ct.param("boundary"), Some("a;b\"c"));
        assert_eq!(ct.param("micalg"), Some("pgp-sha256"));
        assert_eq!(entity.header("x").as_deref(), Some("y"));
        assert_eq!(
            Entity::split(b"X: y\r\n\r\n").content_type().essence,
            "text/plain"
        );
    }

    #[test]
    fn cuts_multipart_parts_without_their_trailing_line_break() {
        let body = b"preamble\r\n--b\r\nA: 1\r\n\r\none\r\n\r\n--b\r\ntwo\r\n--b--\r\nepilogue";
        let parts = multipart_parts(body, "b");
        assert_eq!(parts, vec![&b"A: 1\r\n\r\none\r\n"[..], &b"two"[..]]);
        let lf = multipart_parts(b"--b\nx\n--b\ny\n--b--\n", "b");
        assert_eq!(lf, vec![&b"x"[..], &b"y"[..]]);
        // A boundary that merely starts the same is not a delimiter.
        let longer = multipart_parts(b"--b\r\nx\r\n--bb\r\nstill x\r\n--b--", "b");
        assert_eq!(longer, vec![&b"x\r\n--bb\r\nstill x"[..]]);
    }

    #[test]
    fn canonical_form_has_crlf_and_no_trailing_whitespace() {
        assert_eq!(
            canonicalize(b"a  \nb\t\r\nc\rd \r\n"),
            b"a\r\nb\r\nc\r\nd\r\n".to_vec()
        );
        assert_eq!(canonicalize(b"no break  "), b"no break  ".to_vec());
        assert_eq!(crlf(b"a  \nb\r\nc\r"), b"a  \r\nb\r\nc\r\n".to_vec());
    }

    #[test]
    fn decodes_transfer_encodings() {
        assert_eq!(decode_transfer(b"aGVsbG8=\r\n", Some("base64")), b"hello");
        assert_eq!(
            decode_transfer(b"h=C3=A9llo =\r\nworld", Some("Quoted-Printable")),
            "héllo world".as_bytes()
        );
        assert_eq!(decode_transfer(b"raw", Some("8bit")), b"raw");
    }

    #[test]
    fn base64_lines_wrap_at_76() {
        let text = base64_lines(&[7u8; 100]);
        assert!(text.lines().all(|line| line.len() <= 76));
        assert!(text.ends_with("\r\n"));
        assert_eq!(
            STANDARD.decode(text.replace("\r\n", "")).unwrap(),
            vec![7u8; 100]
        );
    }

    #[test]
    fn quoted_printable_round_trips_and_keeps_lines_short() {
        let text = "caf\u{e9} = 100% \u{4f60}\u{597d}  \r\n\ttrailing \r\n".to_owned()
            + &"word ".repeat(40)
            + "\r\nlast";
        let encoded = encode_quoted_printable(text.as_bytes());
        assert!(encoded.is_ascii());
        assert!(encoded.split("\r\n").all(|line| line.len() <= 76));
        assert!(encoded.contains("caf=C3=A9 =3D 100% "));
        assert!(encoded.contains("trailing=20\r\n"));
        assert_eq!(decode_quoted_printable(encoded.as_bytes()), text.as_bytes());
    }
}
