//! Files a sender pasted into the text of a message instead of attaching
//! them: uuencode (and its base64 variant), yEnc and BinHex 4.0 blocks.
//! [`extract`] cuts the blocks out of a text body and returns what they
//! held as files, so the reader sees the words and a list of attachments.
//!
//! A block counts only when it is whole and sound: uuencode needs its `end`
//! line, yEnc its `=yend` line, BinHex its closing colon and the CRCs of its
//! header and data fork. Anything less stays in the text.

use base64::Engine as _;

use super::MAX_UNPACKED_FILES;
use crate::compose::mime_type_for;

/// A file a text body carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Found {
    /// The name the block gave, without any directory.
    pub name: String,
    pub data: Vec<u8>,
}

impl Found {
    pub(super) fn mime_type(&self) -> &'static str {
        mime_type_for(&self.name)
    }
}

/// A text body without its encoded blocks, and the files they held.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Extracted {
    pub rest: Vec<u8>,
    pub files: Vec<Found>,
}

/// Whether `body` may hold a block: the cheap test before any line is read.
fn candidate(body: &[u8]) -> bool {
    const MARKS: [&[u8]; 4] = [b"begin", b"=ybegin ", b"BinHex 4.0", b"binhex 4.0"];
    MARKS
        .iter()
        .any(|mark| body.windows(mark.len()).any(|window| window == *mark))
}

/// What the blocks of a message's text parts may still give together.
pub(super) struct Budget {
    files: usize,
    binhex: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            files: MAX_UNPACKED_FILES,
            binhex: MAX_BINHEX,
        }
    }
}

/// The files of the encoded blocks in `body`, and what remains of it;
/// `None` when it holds no block. Blocks past the `budget`, which it lowers
/// by what it takes, stay in the text.
pub(super) fn extract(body: &[u8], budget: &mut Budget) -> Option<Extracted> {
    if !candidate(body) {
        return None;
    }
    let lines: Vec<&[u8]> = body.split_inclusive(|byte| *byte == b'\n').collect();
    // Any line may be yEnc data, so a block without its end line reads to the
    // end of the text. After the last end line none is tried: each would read
    // it all again.
    let yenc_end = lines
        .iter()
        .rposition(|line| line.starts_with(YENC_END))
        .unwrap_or(0);
    let mut rest = Vec::with_capacity(body.len());
    let mut files = Vec::new();
    let mut at = 0;
    while let Some(line) = lines.get(at) {
        let block = (budget.files > 0)
            .then(|| {
                uu(&lines, at)
                    .or_else(|| (at < yenc_end).then(|| yenc(&lines, at)).flatten())
                    .or_else(|| binhex(&lines, at, &mut budget.binhex))
            })
            .flatten();
        match block {
            Some((file, used)) => {
                files.push(file);
                budget.files -= 1;
                at += used;
            }
            None => {
                rest.extend_from_slice(line);
                at += 1;
            }
        }
    }
    (!files.is_empty()).then_some(Extracted { rest, files })
}

/// A line without its line break.
fn trimmed(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// A file name without a directory, as text.
fn file_name(raw: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    let name = text
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    (!name.is_empty() && name != "." && name != "..").then_some(name)
}

// uuencode

/// A uuencoded block starting at line `at`: its file and the lines it
/// spans.
fn uu(lines: &[&[u8]], at: usize) -> Option<(Found, usize)> {
    let head = trimmed(lines.get(at)?);
    let (rest, base64) = match head.strip_prefix(b"begin-base64 ") {
        Some(rest) => (rest, true),
        None => (head.strip_prefix(b"begin ")?, false),
    };
    let rest = rest.trim_ascii_start();
    let space = rest.iter().position(|byte| *byte == b' ')?;
    let (mode, name) = rest.split_at(space);
    if !(3..=4).contains(&mode.len()) || !mode.iter().all(|byte| (b'0'..=b'7').contains(byte)) {
        return None;
    }
    let name = file_name(name)?;
    let mut data = Vec::new();
    let mut base64_text = String::new();
    let mut used = 1;
    let mut data_lines = 0_usize;
    loop {
        let line = trimmed(lines.get(at + used)?);
        used += 1;
        if base64 {
            if line == b"====" {
                data = base64::engine::general_purpose::STANDARD
                    .decode(base64_text.as_bytes())
                    .ok()?;
                break;
            }
            // A line that is no base64 ends the attempt here, not at the
            // end mark: the next `begin` line is such a line, so no line is
            // read for two blocks.
            let line = std::str::from_utf8(line).ok()?.trim();
            if !line.bytes().all(is_base64) {
                return None;
            }
            base64_text.push_str(line);
            continue;
        }
        if line == b"end" {
            if data_lines == 0 {
                return None;
            }
            break;
        }
        data_lines += 1;
        if !uu_line(line, &mut data) {
            return None;
        }
    }
    Some((Found { name, data }, used))
}

fn is_base64(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=')
}

/// Decodes one data line of a uuencoded block into `out`; `false` when the
/// line is not one.
fn uu_line(line: &[u8], out: &mut Vec<u8>) -> bool {
    let Some((&length, chars)) = line.split_first() else {
        // A blank line stands for a line of spaces cut short.
        return true;
    };
    if !(0x20..=0x60).contains(&length) || !chars.iter().all(|byte| (0x20..=0x60).contains(byte)) {
        return false;
    }
    let length = usize::from(length.wrapping_sub(0x20) & 0x3F);
    let groups = length.div_ceil(3);
    let value = |index: usize| {
        chars
            .get(index)
            .map_or(0, |byte| byte.wrapping_sub(0x20) & 0x3F)
    };
    let mut decoded = Vec::with_capacity(groups * 3);
    for group in 0..groups {
        let (a, b, c, d) = (
            value(group * 4),
            value(group * 4 + 1),
            value(group * 4 + 2),
            value(group * 4 + 3),
        );
        decoded.push((a << 2) | (b >> 4));
        decoded.push((b << 4) | (c >> 2));
        decoded.push((c << 6) | d);
    }
    decoded.truncate(length);
    out.extend_from_slice(&decoded);
    true
}

// yEnc

/// What the line that ends a block starts with.
const YENC_END: &[u8] = b"=yend";

/// A yEnc block starting at line `at`.
fn yenc(lines: &[&[u8]], at: usize) -> Option<(Found, usize)> {
    let head = trimmed(lines.get(at)?);
    let params = head.strip_prefix(b"=ybegin ")?;
    let name = file_name(param_tail(params, b"name=")?)?;
    let size = number(param(params, b"size=")?)?;
    let mut used = 1;
    let mut range: Option<(u64, u64)> = None;
    if let Some(line) = lines.get(at + used).map(|line| trimmed(line))
        && let Some(part) = line.strip_prefix(b"=ypart ")
    {
        range = Some((
            number(param(part, b"begin=")?)?,
            number(param(part, b"end=")?)?,
        ));
        used += 1;
    }
    let mut data = Vec::new();
    let mut escaped = false;
    loop {
        let line = trimmed(lines.get(at + used)?);
        used += 1;
        if line.starts_with(YENC_END) {
            break;
        }
        for &byte in line {
            if escaped {
                data.push(byte.wrapping_sub(64).wrapping_sub(42));
                escaped = false;
            } else if byte == b'=' {
                escaped = true;
            } else {
                data.push(byte.wrapping_sub(42));
            }
        }
    }
    // A piece of a file split over several messages is named for its range.
    let name = match range {
        Some((first, last)) if first != 1 || last != size => format!("{name}.part{first}-{last}"),
        _ => name,
    };
    Some((Found { name, data }, used))
}

/// The value of `key` in a line of `key=value` words (not the last one,
/// which `param_tail` reads).
fn param<'a>(params: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    params
        .split(|byte| *byte == b' ')
        .find_map(|word| word.strip_prefix(key))
}

/// What follows `key` up to the end of the line: the file name, which may
/// hold spaces.
fn param_tail<'a>(params: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let at = params.windows(key.len()).position(|window| window == key)?;
    params.get(at + key.len()..)
}

fn number(text: &[u8]) -> Option<u64> {
    std::str::from_utf8(text).ok()?.parse().ok()
}

// BinHex 4.0

/// How many bytes the BinHex blocks of one message may hold together. Their
/// run-length coding can make 95 bytes of each character; without it, a
/// message of 25 MB carries less than a third of this.
const MAX_BINHEX: usize = 64 << 20;

const BINHEX_ALPHABET: &[u8; 64] =
    b"!\"#$%&'()*+,-012345689@ABCDEFGHIJKLMNPQRSTUVXYZ[`abcdefhijklmpqr";

/// A BinHex 4.0 block starting at line `at`: the banner, then the coded
/// text between two colons. Its file may have `left` bytes, which it uses up.
fn binhex(lines: &[&[u8]], at: usize, left: &mut usize) -> Option<(Found, usize)> {
    let banner = trimmed(lines.get(at)?);
    if !banner
        .windows(11)
        .any(|window| window.eq_ignore_ascii_case(b"BinHex 4.0)"))
        || !banner.starts_with(b"(This file must be converted")
    {
        return None;
    }
    let mut used = 1;
    let mut coded = Vec::new();
    let mut open = false;
    loop {
        let line = trimmed(lines.get(at + used)?);
        used += 1;
        if !open && line.is_empty() {
            continue;
        }
        for &byte in line {
            if byte == b':' {
                if open {
                    return binhex_file(&coded, left).map(|file| (file, used));
                }
                open = true;
            } else if !open {
                return None;
            } else if !byte.is_ascii_whitespace() {
                coded.push(byte);
            }
        }
        if !open {
            return None;
        }
    }
}

/// Undoes BinHex's run-length coding (`X 0x90 n` is `n` of X, `0x90 0x00` a
/// 0x90) until `bytes` has `length` bytes, or the rest of a run more; `None`
/// when `packed` has fewer.
fn expand(packed: &mut impl Iterator<Item = u8>, bytes: &mut Vec<u8>, length: usize) -> Option<()> {
    while bytes.len() < length {
        let byte = packed.next()?;
        if byte != 0x90 {
            bytes.push(byte);
            continue;
        }
        let count = packed.next()?;
        if count == 0 {
            bytes.push(0x90);
        } else {
            let last = *bytes.last()?;
            bytes.extend(std::iter::repeat_n(last, usize::from(count) - 1));
        }
    }
    Some(())
}

/// The data fork of the file a BinHex text codes, when it has at most `left`
/// bytes, which it uses up. Nothing is expanded beyond the length the header
/// gives, and that counts only once the header's CRC holds.
fn binhex_file(coded: &[u8], left: &mut usize) -> Option<Found> {
    let mut sixes = Vec::with_capacity(coded.len());
    for byte in coded {
        sixes.push(u8::try_from(BINHEX_ALPHABET.iter().position(|mark| mark == byte)?).ok()?);
    }
    let mut packed = Vec::with_capacity(sixes.len() * 3 / 4 + 3);
    for group in sixes.chunks(4) {
        let value = |index: usize| group.get(index).copied().unwrap_or(0);
        let (a, b, c, d) = (value(0), value(1), value(2), value(3));
        packed.push((a << 2) | (b >> 4));
        if group.len() > 2 {
            packed.push((b << 4) | (c >> 2));
        }
        if group.len() > 3 {
            packed.push((c << 6) | d);
        }
    }
    let mut bytes = Vec::with_capacity(packed.len());
    let mut packed = packed.into_iter();
    expand(&mut packed, &mut bytes, 1)?;
    let name_length = usize::from(*bytes.first()?);
    // version(1) type(4) creator(4) flags(2) data length(4) resource length(4)
    let fixed = 1 + name_length + 1 + 4 + 4 + 2;
    let header_end = fixed + 8;
    let data_start = header_end + 2;
    expand(&mut packed, &mut bytes, data_start)?;
    let name = file_name(bytes.get(1..1 + name_length)?)?;
    let data_length = usize::try_from(u32::from_be_bytes(
        bytes.get(fixed..fixed + 4)?.try_into().ok()?,
    ))
    .ok()?;
    let header_crc = u16::from_be_bytes(bytes.get(header_end..data_start)?.try_into().ok()?);
    if crc(bytes.get(..header_end)?) != header_crc {
        return None;
    }
    *left = left.checked_sub(data_length)?;
    let data_end = data_start + data_length;
    expand(&mut packed, &mut bytes, data_end + 2)?;
    let data_crc = u16::from_be_bytes(bytes.get(data_end..data_end + 2)?.try_into().ok()?);
    if crc(bytes.get(data_start..data_end)?) != data_crc {
        return None;
    }
    bytes.truncate(data_end);
    bytes.drain(..data_start);
    Some(Found { name, data: bytes })
}

/// The CRC-16 (polynomial 0x1021) BinHex uses: the bytes, then two zeros.
fn crc(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for byte in bytes.iter().chain([0_u8, 0].iter()) {
        for bit in (0..8).rev() {
            let carry = crc & 0x8000 != 0;
            crc = (crc << 1) | u16::from((byte >> bit) & 1);
            if carry {
                crc ^= 0x1021;
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract(body: &[u8]) -> Option<Extracted> {
        super::extract(body, &mut Budget::default())
    }

    fn uuencode(name: &str, data: &[u8]) -> String {
        let mut out = format!("begin 644 {name}\n");
        for chunk in data.chunks(45) {
            let length = u8::try_from(chunk.len()).unwrap();
            out.push(char::from(if length == 0 { b'`' } else { length + 32 }));
            for group in chunk.chunks(3) {
                let byte = |index: usize| group.get(index).copied().unwrap_or(0);
                let (a, b, c) = (byte(0), byte(1), byte(2));
                for value in [
                    a >> 2,
                    ((a & 3) << 4) | (b >> 4),
                    ((b & 15) << 2) | (c >> 6),
                    c & 63,
                ] {
                    out.push(char::from(if value == 0 { b'`' } else { value + 32 }));
                }
            }
            out.push('\n');
        }
        out.push_str("`\nend\n");
        out
    }

    fn yencode(name: &str, data: &[u8], part: Option<(u64, u64)>, size: usize) -> Vec<u8> {
        let mut out = format!("=ybegin line=128 size={size} name={name}\r\n").into_bytes();
        if let Some((begin, end)) = part {
            out.extend_from_slice(format!("=ypart begin={begin} end={end}\r\n").as_bytes());
        }
        for chunk in data.chunks(100) {
            for &byte in chunk {
                let coded = byte.wrapping_add(42);
                if matches!(coded, 0 | 10 | 13 | b'=') {
                    out.push(b'=');
                    out.push(coded.wrapping_add(64));
                } else {
                    out.push(coded);
                }
            }
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(format!("=yend size={}\r\n", data.len()).as_bytes());
        out
    }

    fn binhex(name: &str, data: &[u8]) -> String {
        let mut packed = binhex_header(name, u32::try_from(data.len()).unwrap());
        packed.extend(escaped(data));
        packed.extend(escaped(&crc(data).to_be_bytes()));
        packed.extend(escaped(&crc(&[]).to_be_bytes()));
        binhex_text(&packed)
    }

    /// The header of a file with `data_length` bytes, and its CRC.
    fn binhex_header(name: &str, data_length: u32) -> Vec<u8> {
        let mut bytes = vec![u8::try_from(name.len()).unwrap()];
        bytes.extend_from_slice(name.as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(b"TEXTttxt");
        bytes.extend_from_slice(&[0, 0]);
        bytes.extend_from_slice(&data_length.to_be_bytes());
        bytes.extend_from_slice(&0_u32.to_be_bytes());
        let header_crc = crc(&bytes);
        bytes.extend_from_slice(&header_crc.to_be_bytes());
        escaped(&bytes)
    }

    /// `bytes` with the mark of a run escaped.
    fn escaped(bytes: &[u8]) -> Vec<u8> {
        let mut packed = Vec::new();
        for &byte in bytes {
            packed.push(byte);
            if byte == 0x90 {
                packed.push(0);
            }
        }
        packed
    }

    /// The block that codes `packed`, six bits at a time.
    fn binhex_text(packed: &[u8]) -> String {
        let mut text = String::new();
        for group in packed.chunks(3) {
            let byte = |index: usize| group.get(index).copied().unwrap_or(0);
            let (a, b, c) = (byte(0), byte(1), byte(2));
            let values = [
                a >> 2,
                ((a & 3) << 4) | (b >> 4),
                ((b & 15) << 2) | (c >> 6),
                c & 63,
            ];
            for value in values.iter().take(group.len() + 1) {
                text.push(char::from(BINHEX_ALPHABET[usize::from(*value)]));
            }
        }
        let mut out = String::from("(This file must be converted with BinHex 4.0)\n:");
        let mut line = 1;
        for ch in text.chars() {
            if line == 64 {
                out.push('\n');
                line = 0;
            }
            out.push(ch);
            line += 1;
        }
        out.push_str(":\n");
        out
    }

    fn sample() -> Vec<u8> {
        (0..=255_u8).cycle().take(1000).collect()
    }

    #[test]
    fn a_uuencoded_block_becomes_a_file_and_leaves_the_text() {
        let data = sample();
        let body = format!("Hello\n\n{}\nBye\n", uuencode("dir/data.bin", &data));
        let found = extract(body.as_bytes()).unwrap();
        assert_eq!(found.rest, b"Hello\n\n\nBye\n");
        assert_eq!(
            found.files,
            vec![Found {
                name: "data.bin".to_owned(),
                data
            }]
        );
    }

    #[test]
    fn a_uuencoded_text_with_a_partial_last_group_keeps_its_length() {
        for length in [1, 2, 3, 4, 44, 45, 46, 47] {
            let data: Vec<u8> = (0..length)
                .map(|n| u8::try_from(n * 7 % 251).unwrap())
                .collect();
            let found = extract(uuencode("a.txt", &data).as_bytes()).unwrap();
            assert_eq!(
                found.files.first().map(|file| &file.data),
                Some(&data),
                "{length}"
            );
        }
    }

    #[test]
    fn a_begin_line_without_data_and_end_is_just_text() {
        assert_eq!(extract(b"begin 644 notes\nand then nothing\n"), None);
        assert_eq!(extract(b"We begin 644 at dawn.\n"), None);
        assert_eq!(extract(b"begin 644 a.txt\nend\n"), None);
    }

    #[test]
    fn a_uuencoded_base64_block_is_read() {
        let body = b"begin-base64 644 hello.txt\naGVsbG8gd29ybGQ=\n====\n";
        let found = extract(body).unwrap();
        assert_eq!(found.files[0].name, "hello.txt");
        assert_eq!(found.files[0].data, b"hello world");
        assert_eq!(found.files[0].mime_type(), "text/plain");
    }

    #[test]
    fn a_yenc_block_becomes_a_file_even_with_escaped_bytes() {
        let data = sample();
        let mut body = b"see attached\r\n".to_vec();
        body.extend(yencode("my picture.bin", &data, None, data.len()));
        body.extend_from_slice(b"thanks\r\n");
        let found = extract(&body).unwrap();
        assert_eq!(found.rest, b"see attached\r\nthanks\r\n");
        assert_eq!(found.files.len(), 1);
        assert_eq!(found.files[0].name, "my picture.bin");
        assert_eq!(found.files[0].data, data);
    }

    #[test]
    fn a_yenc_piece_of_a_larger_file_is_named_for_its_range() {
        let data = sample();
        let body = yencode("big.bin", &data, Some((1001, 2000)), 5000);
        let found = extract(&body).unwrap();
        assert_eq!(found.files[0].name, "big.bin.part1001-2000");
        assert_eq!(found.files[0].data, data);
        let whole = yencode("big.bin", &data, Some((1, 1000)), 1000);
        assert_eq!(extract(&whole).unwrap().files[0].name, "big.bin");
    }

    #[test]
    fn a_yenc_block_without_its_end_line_stays() {
        let mut body = yencode("a.bin", b"abc", None, 3);
        body.truncate(body.len() - b"=yend size=3\r\n".len());
        assert_eq!(extract(&body), None);
    }

    /// Quadratic scanning would take hours: the test runner's time limit
    /// fails it.
    #[test]
    fn blocks_that_never_end_take_linear_time() {
        for line in [
            "=ybegin size=1 name=a\n",
            "begin-base64 644 a\n",
            "begin 644 a\n",
        ] {
            let unended = line.repeat(1_000_000 / line.len());
            assert_eq!(extract(unended.as_bytes()), None, "{line}");
        }

        // An end mark after them all belongs to the last block only.
        let mut body = "begin-base64 644 a\n".repeat(50_000);
        body.push_str("aGk=\n====\n");
        let extracted = extract(body.as_bytes()).unwrap();
        assert_eq!(extracted.files.len(), 1);
        assert_eq!(extracted.files[0].data, b"hi");
        assert_eq!(
            extracted.rest,
            "begin-base64 644 a\n".repeat(49_999).into_bytes()
        );

        // A whole yEnc block is found ahead of the ones without an end.
        let mut body = yencode("a.bin", b"data", None, 4);
        body.extend_from_slice("\n=ybegin size=1 name=a".repeat(45_000).as_bytes());
        let extracted = extract(&body).unwrap();
        assert_eq!(extracted.files.len(), 1);
        assert_eq!(extracted.files[0].data, b"data");
    }

    #[test]
    fn a_binhex_block_gives_its_data_fork() {
        let mut data = sample();
        data.extend_from_slice(&[0x90, 0x90, 0x00]);
        let body = format!("Mac file:\n\n{}\nend\n", binhex("Report", &data));
        let found = extract(body.as_bytes()).unwrap();
        assert_eq!(found.rest, b"Mac file:\n\n\nend\n");
        assert_eq!(found.files[0].name, "Report");
        assert_eq!(found.files[0].data, data);
    }

    #[test]
    fn a_binhex_block_coded_in_runs_gives_all_its_bytes() {
        let data = vec![0; 255_000];
        let mut packed = binhex_header("Disk", 255_000);
        packed.extend([0, 0x90, 0xFF].repeat(1000));
        packed.extend(escaped(&crc(&data).to_be_bytes()));
        packed.extend(escaped(&crc(&[]).to_be_bytes()));
        let found = extract(binhex_text(&packed).as_bytes()).unwrap();
        assert_eq!(found.files.len(), 1);
        assert_eq!(found.files[0].name, "Disk");
        assert!(found.files[0].data == data);
    }

    #[test]
    fn binhex_runs_expand_no_further_than_a_sound_header_allows() {
        let runs = [0x90, 0xFF].repeat(100_000);
        let mut bytes = vec![b'a'];
        expand(&mut runs.iter().copied(), &mut bytes, 100).unwrap();
        assert!(bytes.len() < 100 + 255, "{}", bytes.len());

        // No sound header, and one that claims four gigabytes.
        let unsound = [b"\x01a".as_slice(), runs.as_slice()].concat();
        let greedy = [binhex_header("a", u32::MAX), vec![0], runs].concat();
        for packed in [unsound, greedy] {
            assert_eq!(extract(binhex_text(&packed).as_bytes()), None);
        }

        // The blocks of a text share what they may hold.
        let text = binhex("Report", b"some data");
        let lines: Vec<&[u8]> = text
            .as_bytes()
            .split_inclusive(|byte| *byte == b'\n')
            .collect();
        let mut left = 10;
        assert!(super::binhex(&lines, 0, &mut left).is_some());
        assert_eq!(left, 1);
        assert_eq!(super::binhex(&lines, 0, &mut left), None);
    }

    #[test]
    fn a_listed_file_is_the_one_its_number_opens() {
        // The first text claims all the room there is for BinHex, so the
        // block of the second stays in the text and the picture is its first
        // file.
        let mut claim = binhex_header("claim", u32::try_from(MAX_BINHEX).unwrap());
        claim.push(0);
        let second = format!(
            "{}{}",
            binhex("hidden.exe", b"hidden"),
            uuencode("photo.jpg", b"photo")
        );
        let raw = format!(
            "Content-Type: multipart/mixed; boundary=b\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\n{}\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\n{second}\r\n--b--\r\n",
            binhex_text(&claim),
        );
        let body = crate::parse::body(fluxmail_proto::MessageId::new(1), raw.as_bytes());
        let listed: Vec<_> = body
            .attachments
            .iter()
            .map(|file| (file.name.as_deref(), file.part.clone()))
            .collect();
        let [(name, part)] = listed.as_slice() else {
            panic!("{listed:?}");
        };
        assert_eq!(*name, Some("photo.jpg"));
        assert_eq!(
            crate::parse::part(raw.as_bytes(), part).as_deref(),
            Some(b"photo".as_slice())
        );
    }

    #[test]
    fn a_binhex_block_with_a_wrong_crc_stays() {
        let coded = binhex("Report", b"some data");
        let mut broken = coded.into_bytes();
        let at = broken.iter().position(|byte| *byte == b':').unwrap() + 20;
        broken[at] = if broken[at] == b'!' { b'"' } else { b'!' };
        assert_eq!(extract(&broken), None);
    }

    #[test]
    fn several_blocks_come_out_in_order() {
        let body = format!(
            "{}middle\n{}",
            uuencode("one.txt", b"first"),
            uuencode("two.txt", b"second")
        );
        let found = extract(body.as_bytes()).unwrap();
        assert_eq!(found.rest, b"middle\n");
        let names: Vec<_> = found.files.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(names, ["one.txt", "two.txt"]);
    }
}
