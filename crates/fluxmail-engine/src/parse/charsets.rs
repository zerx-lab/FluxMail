//! The two stateful Asian character sets `mail-parser` does not decode (it
//! maps them to a replacement character): ISO-2022-KR (RFC 1557) and
//! HZ-GB-2312 (RFC 1843). Both switch between ASCII and a double-byte set
//! with in-band marks, so they are read here and the double-byte runs go to
//! the EUC-KR and GB2312 tables that `mail-parser` already carries.
//!
//! - ISO-2022-KR: `ESC $ ) C` announces KS C 5601 (it is dropped); SO
//!   (0x0E) starts a run of two-byte characters whose bytes lie in
//!   0x21..=0x7E, SI (0x0F) ends it. A line break ends a run too (the RFC
//!   wants every line back in ASCII).
//! - HZ-GB-2312: `~{` starts a run of two-byte characters (bytes in
//!   0x21..=0x7E), `~}` ends it, `~~` is a `~`, and `~` at the end of a line
//!   joins it with the next.

use mail_parser::Charset;

/// A stateful character set read here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stateful {
    Iso2022Kr,
    Hz,
}

impl Stateful {
    /// The set a charset label (any case) names.
    fn of(label: &str) -> Option<Self> {
        let label = label.trim().to_ascii_lowercase().replace('_', "-");
        match label.as_str() {
            "iso-2022-kr" | "csiso2022kr" => Some(Self::Iso2022Kr),
            "hz-gb-2312" | "hz" => Some(Self::Hz),
            _ => None,
        }
    }
}

/// The text of `bytes` in the charset `label` names, when that is
/// ISO-2022-KR or HZ-GB-2312; `None` for any other charset (which
/// `mail-parser` reads).
pub(super) fn decode(label: &str, bytes: &[u8]) -> Option<String> {
    Some(match Stateful::of(label)? {
        Stateful::Iso2022Kr => iso_2022_kr(bytes),
        Stateful::Hz => hz(bytes),
    })
}

/// Whether `bytes` mention one of the two sets by name, as an encoded word
/// or a `charset` parameter would: the cheap test before any decoding.
pub(super) fn mentions(bytes: &[u8]) -> bool {
    const NAMES: [&[u8]; 3] = [b"iso-2022-kr", b"hz-gb-2312", b"csiso2022kr"];
    NAMES.iter().any(|name| {
        bytes
            .windows(name.len())
            .any(|window| window.eq_ignore_ascii_case(name))
    })
}

/// A run of double-byte characters: `pairs` hold the 7-bit bytes, in twos.
fn flush(pairs: &mut Vec<u8>, label: &[u8], out: &mut String) {
    if pairs.is_empty() {
        return;
    }
    // A dangling lead byte has no trail: it is dropped.
    if pairs.len() % 2 == 1 {
        pairs.pop();
    }
    for byte in pairs.iter_mut() {
        *byte |= 0x80;
    }
    match Charset::from_label(label) {
        Some(charset) => out.push_str(&charset.decode_checked(pairs).0),
        None => out.push(char::REPLACEMENT_CHARACTER),
    }
    pairs.clear();
}

fn iso_2022_kr(bytes: &[u8]) -> String {
    const SO: u8 = 0x0E;
    const SI: u8 = 0x0F;
    const ESC: u8 = 0x1B;
    let mut out = String::with_capacity(bytes.len());
    let mut ascii: Vec<u8> = Vec::new();
    let mut pairs: Vec<u8> = Vec::new();
    let mut korean = false;
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        at += 1;
        // The designator `ESC $ ) C`: nothing to show.
        if byte == ESC && bytes.get(at..at + 3) == Some(b"$)C") {
            at += 3;
            continue;
        }
        match byte {
            SO => {
                flush_ascii(&mut ascii, &mut out);
                korean = true;
            }
            SI => {
                flush(&mut pairs, b"euc-kr", &mut out);
                korean = false;
            }
            b'\r' | b'\n' => {
                flush(&mut pairs, b"euc-kr", &mut out);
                korean = false;
                ascii.push(byte);
            }
            0x21..=0x7E if korean => {
                flush_ascii(&mut ascii, &mut out);
                pairs.push(byte);
            }
            // A space or control character inside a run is plain ASCII.
            _ => {
                flush(&mut pairs, b"euc-kr", &mut out);
                ascii.push(byte);
            }
        }
    }
    flush(&mut pairs, b"euc-kr", &mut out);
    flush_ascii(&mut ascii, &mut out);
    out
}

fn hz(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut ascii: Vec<u8> = Vec::new();
    let mut pairs: Vec<u8> = Vec::new();
    let mut chinese = false;
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        at += 1;
        if byte == b'~' {
            match bytes.get(at) {
                Some(b'{') if !chinese => {
                    flush_ascii(&mut ascii, &mut out);
                    chinese = true;
                    at += 1;
                    continue;
                }
                Some(b'}') if chinese => {
                    flush(&mut pairs, b"gb2312", &mut out);
                    chinese = false;
                    at += 1;
                    continue;
                }
                Some(b'~') if !chinese => {
                    ascii.push(b'~');
                    at += 1;
                    continue;
                }
                Some(b'\n') => {
                    at += 1;
                    continue;
                }
                Some(b'\r') if bytes.get(at + 1) == Some(&b'\n') => {
                    at += 2;
                    continue;
                }
                _ => {}
            }
        }
        if chinese && (0x21..=0x7E).contains(&byte) {
            flush_ascii(&mut ascii, &mut out);
            pairs.push(byte);
        } else {
            if chinese {
                // A line break ends a run even without `~}`.
                flush(&mut pairs, b"gb2312", &mut out);
                if matches!(byte, b'\r' | b'\n') {
                    chinese = false;
                }
            }
            ascii.push(byte);
        }
    }
    flush(&mut pairs, b"gb2312", &mut out);
    flush_ascii(&mut ascii, &mut out);
    out
}

/// The ASCII bytes collected so far, as text.
fn flush_ascii(ascii: &mut Vec<u8>, out: &mut String) {
    out.extend(ascii.iter().map(|byte| char::from(*byte & 0x7F)));
    ascii.clear();
}

/// The text of a header field value that holds encoded words (RFC 2047) in
/// ISO-2022-KR or HZ-GB-2312, read as `mail-parser` cannot: each word is
/// decoded, words separated by white space only are joined, and the rest of
/// the text stays. `None` when the value has no such word.
pub(super) fn header_text(value: &str) -> Option<String> {
    if !mentions(value.as_bytes()) {
        return None;
    }
    let mut out = String::with_capacity(value.len());
    let mut after_word = false;
    let mut gap = String::new();
    let mut found = false;
    for token in value.split_inclusive(char::is_whitespace) {
        let word = token.trim_end_matches(char::is_whitespace);
        let space = token.get(word.len()..).unwrap_or_default();
        match encoded_word(word) {
            Some(text) => {
                // White space between two encoded words is not text.
                if !after_word {
                    out.push_str(&gap);
                }
                out.push_str(&text);
                found |= Stateful::of(word.split('?').nth(1).unwrap_or_default()).is_some();
                after_word = true;
                gap.clear();
                gap.push_str(space);
            }
            None => {
                out.push_str(&gap);
                gap.clear();
                out.push_str(word);
                gap.push_str(space);
                after_word = false;
            }
        }
    }
    out.push_str(&gap);
    found.then_some(out)
}

/// The text of one encoded word (`=?charset?B?...?=`); `None` for text that
/// is not one, or whose charset is unknown.
fn encoded_word(word: &str) -> Option<String> {
    let inner = word.strip_prefix("=?")?.strip_suffix("?=")?;
    let mut parts = inner.splitn(3, '?');
    let charset = parts.next()?;
    let encoding = parts.next()?;
    let payload = parts.next()?;
    let bytes = match encoding {
        "B" | "b" => base64_decode(payload)?,
        "Q" | "q" => q_decode(payload)?,
        _ => return None,
    };
    match decode(charset, &bytes) {
        Some(text) => Some(text),
        None => {
            let charset = Charset::from_label(charset.split('*').next()?.as_bytes())?;
            Some(charset.decode_checked(&bytes).0.into_owned())
        }
    }
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text.trim_end_matches('='))
        .ok()
        .or_else(|| {
            base64::engine::general_purpose::STANDARD_NO_PAD
                .decode(text.trim_end_matches('='))
                .ok()
        })
}

fn q_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        at += 1;
        match byte {
            b'_' => out.push(b' '),
            b'=' => {
                let hex = text.get(at..at + 2)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                at += 2;
            }
            _ => out.push(byte),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "한국어" in KS C 5601, the 7-bit form ISO-2022-KR carries.
    const HANGUL_7BIT: &[u8] = b"\x47\x51\x31\x39\x3E\x6E";

    fn iso_2022_kr_message() -> Vec<u8> {
        let mut bytes = b"\x1b$)C".to_vec();
        bytes.extend_from_slice(b"Hello \x0e");
        bytes.extend_from_slice(HANGUL_7BIT);
        bytes.extend_from_slice(b"\x0f world\r\nline two\r\n");
        bytes
    }

    #[test]
    fn iso_2022_kr_switches_with_shift_out_and_shift_in() {
        assert_eq!(
            decode("ISO-2022-KR", &iso_2022_kr_message()).as_deref(),
            Some("Hello 한국어 world\r\nline two\r\n")
        );
    }

    #[test]
    fn iso_2022_kr_returns_to_ascii_at_a_line_break() {
        let mut bytes = b"\x1b$)C\x0e".to_vec();
        bytes.extend_from_slice(HANGUL_7BIT);
        bytes.extend_from_slice(b"\r\nabc\r\n");
        assert_eq!(
            decode("iso-2022-kr", &bytes).as_deref(),
            Some("한국어\r\nabc\r\n")
        );
    }

    #[test]
    fn hz_switches_with_tilde_marks() {
        // "中文" is D6D0 CEC4 in GB2312; HZ writes the bytes without the
        // high bit.
        let bytes = b"abc ~{VPND~} def ~~ ghi";
        assert_eq!(
            decode("HZ-GB-2312", bytes).as_deref(),
            Some("abc 中文 def ~ ghi")
        );
    }

    #[test]
    fn hz_joins_a_line_continued_with_a_tilde() {
        assert_eq!(
            decode("hz-gb-2312", b"abc~\ndef").as_deref(),
            Some("abcdef")
        );
    }

    #[test]
    fn other_charsets_are_not_read_here() {
        assert_eq!(decode("utf-8", b"abc"), None);
        assert_eq!(decode("euc-kr", b"abc"), None);
    }

    #[test]
    fn an_encoded_word_in_iso_2022_kr_reads_in_a_header() {
        use base64::Engine as _;
        let mut payload = b"\x1b$)C\x0e".to_vec();
        payload.extend_from_slice(HANGUL_7BIT);
        payload.push(0x0F);
        let word = base64::engine::general_purpose::STANDARD.encode(&payload);
        let value = format!("Re: =?ISO-2022-KR?B?{word}?= =?ISO-2022-KR?B?{word}?= end");
        assert_eq!(header_text(&value).as_deref(), Some("Re: 한국어한국어 end"));
        assert_eq!(header_text("plain subject"), None);
        assert_eq!(header_text("=?utf-8?B?aGk=?="), None);
    }

    #[test]
    fn a_q_encoded_word_in_hz_reads_in_a_header() {
        assert_eq!(
            header_text("=?HZ-GB-2312?Q?=7E{VPND=7E}?=").as_deref(),
            Some("中文")
        );
    }
}
