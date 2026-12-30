//! What `mail-parser` leaves open about character sets: two it does not
//! decode, text that declares none, and encoded words split inside a
//! character.
//!
//! Text without a (known) charset that is not UTF-8 is read in the charset
//! its HTML `<meta>` names, else in a multi-byte one the message declares
//! elsewhere, else in the one its bytes look like. A single-byte charset fits
//! nearly any bytes, so one declared elsewhere only settles which single-byte
//! charset it is.
//!
//! The two stateful Asian character sets `mail-parser` maps to a replacement
//! character are ISO-2022-KR (RFC 1557) and HZ-GB-2312 (RFC 1843). Both
//! switch between ASCII and a double-byte set with in-band marks, so they are
//! read here and the double-byte runs go to the EUC-KR and GB2312 tables that
//! `mail-parser` already carries.
//!
//! - ISO-2022-KR: `ESC $ ) C` announces KS C 5601 (it is dropped); SO
//!   (0x0E) starts a run of two-byte characters whose bytes lie in
//!   0x21..=0x7E, SI (0x0F) ends it. A line break ends a run too (the RFC
//!   wants every line back in ASCII).
//! - HZ-GB-2312: `~{` starts a run of two-byte characters (bytes in
//!   0x21..=0x7E), `~}` ends it, `~~` is a `~`, and `~` at the end of a line
//!   joins it with the next.

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use mail_parser::Charset;

/// How much of an HTML text is searched for its `<meta>` charset.
const META_PREFIX: usize = 4096;

/// Gives the charsets a message declares, asked for only when some text of it
/// declares none.
pub(super) type Declared<'a> = &'a dyn Fn() -> Vec<Charset>;

/// Whether `label` names ASCII, which `mail-parser` reads as Windows-1252.
fn is_ascii(label: &str) -> bool {
    let label = label.trim().to_ascii_lowercase().replace('_', "-");
    matches!(label.as_str(), "us-ascii" | "ascii" | "ansi-x3.4-1968")
}

/// The charset `label` names, when it says how to read text that is not UTF-8.
/// `us-ascii` does not: it is what a sender that knows of no charset writes.
pub(super) fn legacy(label: &str) -> Option<Charset> {
    let label = label.trim();
    if is_ascii(label) {
        return None;
    }
    Charset::from_label(label.as_bytes()).filter(|charset| {
        !matches!(
            charset,
            Charset::Utf8 | Charset::Utf7 | Charset::Utf16 | Charset::Utf16Le | Charset::Utf16Be
        )
    })
}

/// Whether every byte is a character of its own in `charset`.
fn is_single_byte(charset: Charset) -> bool {
    !matches!(
        charset,
        Charset::Utf8
            | Charset::Utf7
            | Charset::Utf16
            | Charset::Utf16Le
            | Charset::Utf16Be
            | Charset::ShiftJis
            | Charset::Big5
            | Charset::EucJp
            | Charset::EucKr
            | Charset::Gb18030
            | Charset::Gbk
            | Charset::Iso2022Jp
            // Among them ISO-2022-KR and HZ-GB-2312.
            | Charset::Replacement
    )
}

/// Whether `bytes` disprove `label`: it names ASCII and they are not, or a
/// single-byte charset and they are UTF-8. Programs leave the mail's default
/// label on text they write in another charset. A 7-bit charset such as
/// ISO-2022-JP is valid UTF-8 as well, so its label counts.
pub(super) fn is_mislabeled(label: &str, bytes: &[u8]) -> bool {
    !bytes.is_ascii()
        && (is_ascii(label)
            || (Charset::from_label(label.trim().as_bytes()).is_some_and(is_single_byte)
                && std::str::from_utf8(bytes).is_ok()))
}

/// The charsets the encoded words in a header block name.
pub(super) fn in_words(block: &[u8]) -> Vec<Charset> {
    String::from_utf8_lossy(block)
        .split("=?")
        .skip(1)
        .filter_map(|word| word.split_once('?'))
        .filter_map(|(label, _)| legacy(label))
        .collect()
}

/// `bytes`, whose charset is not known, as text; `None` when they are best
/// read as UTF-8.
pub(super) fn undeclared(bytes: &[u8], declared: Declared<'_>) -> Option<String> {
    guess(bytes, declared).map(|charset| charset.decode_checked(bytes).0.into_owned())
}

/// A header block in UTF-8; `None` when it is to be read as it is. Only the
/// lines that are not UTF-8 change: they need not come from the same program
/// as the others. Their charset is told from those in `sample`, the block
/// itself or some of its lines.
pub(super) fn utf8_headers(block: &[u8], sample: &[u8], declared: Declared<'_>) -> Option<String> {
    if std::str::from_utf8(block).is_ok() {
        return None;
    }
    let foreign: Vec<u8> = sample
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| std::str::from_utf8(line).is_err())
        .flatten()
        .copied()
        .collect();
    let charset = guess(&foreign, declared)?;
    let mut out = String::with_capacity(block.len());
    for line in block.split_inclusive(|byte| *byte == b'\n') {
        match std::str::from_utf8(line) {
            Ok(line) => out.push_str(line),
            Err(_) => out.push_str(&charset.decode_checked(line).0),
        }
    }
    Some(out)
}

/// The charset to read `bytes` in; `None` for UTF-8.
fn guess(bytes: &[u8], declared: Declared<'_>) -> Option<Charset> {
    if !is_foreign(bytes) {
        return None;
    }
    if let Some(charset) = meta_charset(bytes) {
        return Some(charset);
    }
    let declared = declared();
    let fits = |charset: &Charset| !charset.decode_checked(bytes).1;
    if let Some(charset) = declared
        .iter()
        .copied()
        .filter(|charset| !is_single_byte(*charset))
        .find(fits)
    {
        return Some(charset);
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    let detected = Charset::from_label(detector.guess(None, Utf8Detection::Deny).name().as_bytes());
    if detected.is_some_and(|charset| !is_single_byte(charset)) {
        return detected;
    }
    // Windows-1252 is what ISO-8859-1 reads as, the label programs put on
    // anything: it says nothing against what was detected.
    declared
        .into_iter()
        .filter(|charset| is_single_byte(*charset) && *charset != Charset::Windows1252)
        .find(fits)
        .or(detected)
}

/// Whether `bytes` are not UTF-8, damaged UTF-8 (text cut inside a character)
/// not counted: that has more whole characters than broken ones, which text
/// in another charset does not.
fn is_foreign(bytes: &[u8]) -> bool {
    let mut whole = 0_usize;
    let mut broken = 0_usize;
    for chunk in bytes.utf8_chunks() {
        whole += chunk.valid().chars().filter(|ch| !ch.is_ascii()).count();
        broken += usize::from(!chunk.invalid().is_empty());
    }
    broken > 0 && broken >= whole
}

/// The charset a `<meta>` tag near the start of `html` names, as
/// `charset="gbk"` or in the `content` of an `http-equiv`.
fn meta_charset(html: &[u8]) -> Option<Charset> {
    let head = html.get(..META_PREFIX).unwrap_or(html);
    let head = String::from_utf8_lossy(head).to_ascii_lowercase();
    head.split("<meta").skip(1).find_map(|tag| {
        let (tag, _) = tag.split_once('>')?;
        let (_, value) = tag.split_once("charset")?;
        value
            .trim_start()
            .strip_prefix('=')?
            .split(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '"' | '\'' | ';' | '/'))
            .find(|label| !label.is_empty())
            .and_then(legacy)
    })
}

/// Text in a Windows code page; Windows-1252, the one of nearly all senders,
/// when `page` is missing or unknown.
pub(super) fn decode_code_page(page: Option<u32>, bytes: &[u8]) -> String {
    let label = match page {
        Some(932) => "shift_jis".to_owned(),
        Some(936) => "gbk".to_owned(),
        Some(949 | 51949) => "euc-kr".to_owned(),
        Some(950) => "big5".to_owned(),
        Some(10000) => "macintosh".to_owned(),
        Some(20866) => "koi8-r".to_owned(),
        Some(21866) => "koi8-u".to_owned(),
        Some(20932 | 51932) => "euc-jp".to_owned(),
        Some(50220..=50222) => "iso-2022-jp".to_owned(),
        Some(50225) => "iso-2022-kr".to_owned(),
        Some(52936) => "hz-gb-2312".to_owned(),
        Some(54936) => "gb18030".to_owned(),
        Some(65001) => "utf-8".to_owned(),
        Some(page @ (874 | 1250..=1258)) => format!("windows-{page}"),
        Some(page @ 28591..=28605) => format!("iso-8859-{}", page - 28590),
        _ => "windows-1252".to_owned(),
    };
    decode_label(&label, bytes).unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
}

/// `bytes` in the charset `label` names, whoever reads it; `None` when it is
/// unknown.
pub(super) fn decode_label(label: &str, bytes: &[u8]) -> Option<String> {
    decode(label, bytes).or_else(|| {
        let charset = Charset::from_label(label.as_bytes())?;
        Some(charset.decode_checked(bytes).0.into_owned())
    })
}

/// A header block in which each run of encoded words in one charset is one
/// word; `None` when it has no such run. `mail-parser` decodes the words of a
/// parameter one by one, but senders split them inside a character.
pub(super) fn join_words(block: &str) -> Option<String> {
    use base64::Engine as _;
    let mut out = String::new();
    let mut rest = block;
    let mut joined = false;
    while let Some((before, words)) = rest.find("=?").and_then(|at| rest.split_at_checked(at)) {
        out.push_str(before);
        let Some((label, mut bytes, mut tail)) = split_word(words) else {
            out.push_str("=?");
            rest = words.get(2..).unwrap_or_default();
            continue;
        };
        let mut run = false;
        while let Some((_, more, after)) =
            split_word(tail.trim_start()).filter(|(next, _, _)| next.eq_ignore_ascii_case(label))
        {
            bytes.extend(more);
            tail = after;
            run = true;
        }
        match run.then(|| decode_label(label, &bytes)).flatten() {
            Some(text) => {
                out.push_str("=?utf-8?B?");
                base64::engine::general_purpose::STANDARD.encode_string(text, &mut out);
                out.push_str("?=");
                joined = true;
            }
            None => out.push_str(
                words
                    .get(..words.len().saturating_sub(tail.len()))
                    .unwrap_or_default(),
            ),
        }
        rest = tail;
    }
    out.push_str(rest);
    joined.then_some(out)
}

/// The charset label (without its RFC 2231 language) and the bytes of the
/// encoded word `text` starts with, and what follows it.
fn split_word(text: &str) -> Option<(&str, Vec<u8>, &str)> {
    let mut parts = text.strip_prefix("=?")?.splitn(4, '?');
    let label = parts.next()?.split('*').next()?;
    let encoding = parts.next()?;
    let payload = parts.next()?;
    let rest = parts.next()?.strip_prefix('=')?;
    Some((label, word_bytes(encoding, payload)?, rest))
}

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
    decode_label(charset.split('*').next()?, &word_bytes(encoding, payload)?)
}

/// The bytes the payload of an encoded word stands for.
fn word_bytes(encoding: &str, payload: &str) -> Option<Vec<u8>> {
    match encoding {
        "B" | "b" => base64_decode(payload),
        "Q" | "q" => q_decode(payload),
        _ => None,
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
    fn a_meta_tag_names_the_charset_in_either_form() {
        for tag in [
            "<meta charset=gbk>",
            "<META CharSet = \"GB2312\" />",
            "<meta name=a content=b><meta http-equiv=\"Content-Type\" content=\"text/html; charset=gb2312\">",
        ] {
            assert!(meta_charset(tag.as_bytes()).is_some(), "{tag}");
        }
        // UTF-8 is known to be wrong where this is asked.
        for tag in ["<meta charset=utf-8>", "<meta name=charset>", "charset=gbk"] {
            assert_eq!(meta_charset(tag.as_bytes()), None, "{tag}");
        }
    }

    #[test]
    fn a_single_byte_charset_declared_elsewhere_only_settles_a_single_byte_guess() {
        // "会议通知" in GBK.
        let chinese = b"\xBB\xE1\xD2\xE9\xCD\xA8\xD6\xAA";
        for label in ["iso-8859-1", "windows-1251", "koi8-r"] {
            let declared = || vec![legacy(label).unwrap()];
            assert_eq!(
                undeclared(chinese, &declared).as_deref(),
                Some("会议通知"),
                "{label}"
            );
        }
        // "Привет" in Windows-1251 and KOI8-R.
        for (label, bytes) in [
            ("windows-1251", b"\xCF\xF0\xE8\xE2\xE5\xF2"),
            ("koi8-r", b"\xF0\xD2\xC9\xD7\xC5\xD4"),
        ] {
            let declared = || vec![legacy("iso-8859-1").unwrap(), legacy(label).unwrap()];
            assert_eq!(
                undeclared(bytes, &declared).as_deref(),
                Some("Привет"),
                "{label}"
            );
        }
    }

    #[test]
    fn utf8_cut_inside_a_character_stays_utf8() {
        let cut = &"会议通知".as_bytes()[..11];
        assert_eq!(undeclared(cut, &Vec::new), None);
        assert_eq!(undeclared("会议".as_bytes(), &Vec::new), None);
    }

    #[test]
    fn header_lines_in_utf8_stay_beside_lines_in_another_charset() {
        let mut block = "X-A: é\r\nSubject: ".as_bytes().to_vec();
        block.extend_from_slice(b"\xC4\xE3\xBA\xC3\r\n");
        let gbk = || vec![legacy("gbk").unwrap()];
        assert_eq!(
            utf8_headers(&block, &block, &gbk).as_deref(),
            Some("X-A: é\r\nSubject: 你好\r\n")
        );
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
