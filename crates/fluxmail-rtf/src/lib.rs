//! RTF documents, and the compressed ones (MS-OXRTFCP) Outlook keeps message
//! bodies in: what a client shows of them.
//!
//! [`decompress`] undoes the LZ77 variant Outlook compresses a body with.
//! [`body`] reads the RTF: when it encapsulates HTML (`\fromhtml1`,
//! MS-OXRTFEX) the result is that HTML, taken from the `\*\htmltag`
//! groups and the text outside `\htmlrtf` runs; otherwise it is the plain
//! text of the document.

/// Text in a Windows code page, which is `None` when the document names none.
pub type DecodeCodePage = fn(Option<u32>, &[u8]) -> String;

/// What a rich text body shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Html(String),
    Text(String),
}

/// The text both ends of an LZFu stream start with: the dictionary's first
/// 207 bytes.
const PREBUFFER: &[u8] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \\fmodern \\fscript \\fdecor MS Sans SerifSymbolArialTimes New RomanCourier{\\colortbl\\red0\\green0\\blue0\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";

const DICTIONARY: usize = 4096;
/// "LZFu": a compressed stream.
const COMPRESSED: u32 = 0x7546_5A4C;
/// "MELA": the same header over bytes that are not compressed.
const UNCOMPRESSED: u32 = 0x414C_454D;
const HEADER: usize = 16;

/// The RTF a `PR_RTF_COMPRESSED` property holds. `None` when `data` is no
/// RTF stream; a stream that breaks off gives what came before the break.
pub fn decompress(data: &[u8]) -> Option<Vec<u8>> {
    let word = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
    };
    let raw_size = usize::try_from(word(4)?).ok()?;
    let kind = word(8)?;
    let body = data.get(HEADER..)?;
    match kind {
        UNCOMPRESSED => Some(body.get(..raw_size.min(body.len()))?.to_vec()),
        COMPRESSED => Some(lz(body, raw_size)),
        _ => None,
    }
}

fn lz(body: &[u8], raw_size: usize) -> Vec<u8> {
    let mut dictionary = vec![0_u8; DICTIONARY];
    for (slot, byte) in dictionary.iter_mut().zip(PREBUFFER) {
        *slot = *byte;
    }
    let mut write = PREBUFFER.len();
    // Output is bounded by what the header promises, and by the stream:
    // a reference writes at most 17 bytes per two input bytes.
    let mut out = Vec::with_capacity(raw_size.min(body.len().saturating_mul(9)));
    let mut input = body.iter().copied();
    'stream: while let Some(control) = input.next() {
        for bit in 0..8 {
            if out.len() >= raw_size {
                break 'stream;
            }
            if control & (1 << bit) == 0 {
                let Some(byte) = input.next() else {
                    break 'stream;
                };
                out.push(byte);
                put(&mut dictionary, &mut write, byte);
                continue;
            }
            let (Some(first), Some(second)) = (input.next(), input.next()) else {
                break 'stream;
            };
            let offset = (usize::from(first) << 4) | usize::from(second >> 4);
            let length = usize::from(second & 0x0F) + 2;
            if offset == write {
                break 'stream;
            }
            for step in 0..length {
                let byte = dictionary
                    .get((offset + step) % DICTIONARY)
                    .copied()
                    .unwrap_or_default();
                out.push(byte);
                put(&mut dictionary, &mut write, byte);
            }
        }
    }
    out.truncate(raw_size);
    out
}

fn put(dictionary: &mut [u8], write: &mut usize, byte: u8) {
    if let Some(slot) = dictionary.get_mut(*write) {
        *slot = byte;
    }
    *write = (*write + 1) % DICTIONARY;
}

/// Destinations whose text is not the body.
const SKIPPED: [&str; 24] = [
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "header",
    "headerl",
    "headerr",
    "headerf",
    "footer",
    "footerl",
    "footerr",
    "footerf",
    "footnote",
    "listtable",
    "listoverridetable",
    "rsidtbl",
    "themedata",
    "colorschememapping",
    "datastore",
    "latentstyles",
    "xmlnstbl",
    "fldinst",
    "bkmkstart",
];

/// What an RTF document shows: the HTML it encapsulates, else its text.
/// `None` when nothing is left to show.
pub fn body(rtf: &[u8], decode: DecodeCodePage) -> Option<Body> {
    let html = encapsulates_html(rtf);
    let shown = read(rtf, html, decode);
    let shown = shown.trim();
    if shown.is_empty() {
        return None;
    }
    Some(if html {
        Body::Html(shown.to_owned())
    } else {
        Body::Text(shown.to_owned())
    })
}

/// Whether the document says `\fromhtml1` (or a bare `\fromhtml`).
fn encapsulates_html(rtf: &[u8]) -> bool {
    const WORD: &[u8] = b"\\fromhtml";
    let Some(at) = rtf.windows(WORD.len()).position(|window| window == WORD) else {
        return false;
    };
    rtf.get(at + WORD.len()..)
        .and_then(|rest| rest.first())
        .is_none_or(|byte| *byte != b'0')
}

/// The group state the reader carries.
#[derive(Clone, Copy)]
struct Frame {
    /// Nothing in the group is body text.
    ignore: bool,
    /// The group holds HTML: `{\*\htmltag...}`.
    tag: bool,
    /// Inside a `\htmlrtf` run: RTF that stands for HTML written elsewhere.
    html_rtf: bool,
    /// How many characters follow a `\u` escape as its fallback.
    skip_count: u32,
}

struct Reader<'a> {
    rtf: &'a [u8],
    at: usize,
}

enum Token<'a> {
    Open,
    Close,
    Word(&'a str, Option<i32>),
    Symbol(u8),
    Hex(u8),
    Byte(u8),
}

impl<'a> Reader<'a> {
    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let byte = *self.rtf.get(self.at)?;
            self.at += 1;
            match byte {
                b'{' => return Some(Token::Open),
                b'}' => return Some(Token::Close),
                // Line breaks are layout, not text.
                b'\r' | b'\n' => {}
                b'\\' => return Some(self.control()),
                _ => return Some(Token::Byte(byte)),
            }
        }
    }

    /// What follows a backslash.
    fn control(&mut self) -> Token<'a> {
        let Some(&first) = self.rtf.get(self.at) else {
            return Token::Byte(b'\\');
        };
        if first.is_ascii_alphabetic() {
            let start = self.at;
            while self.rtf.get(self.at).is_some_and(u8::is_ascii_alphabetic) {
                self.at += 1;
            }
            let word = std::str::from_utf8(self.rtf.get(start..self.at).unwrap_or_default())
                .unwrap_or_default();
            let number_start = self.at;
            if self.rtf.get(self.at) == Some(&b'-') {
                self.at += 1;
            }
            while self.rtf.get(self.at).is_some_and(u8::is_ascii_digit) {
                self.at += 1;
            }
            let param =
                std::str::from_utf8(self.rtf.get(number_start..self.at).unwrap_or_default())
                    .ok()
                    .and_then(|digits| digits.parse().ok());
            // One space after a control word belongs to it.
            if self.rtf.get(self.at) == Some(&b' ') {
                self.at += 1;
            }
            return Token::Word(word, param);
        }
        self.at += 1;
        if first == b'\'' {
            let hex = self
                .rtf
                .get(self.at..self.at + 2)
                .and_then(|digits| std::str::from_utf8(digits).ok())
                .and_then(|digits| u8::from_str_radix(digits, 16).ok());
            return match hex {
                Some(byte) => {
                    self.at += 2;
                    Token::Hex(byte)
                }
                None => Token::Symbol(first),
            };
        }
        Token::Symbol(first)
    }
}

/// The text of `rtf`; with `html`, the HTML it encapsulates.
fn read(rtf: &[u8], html: bool, decode: DecodeCodePage) -> String {
    let mut reader = Reader { rtf, at: 0 };
    let mut out = Output {
        text: String::new(),
        pending: Vec::new(),
        high: None,
        codepage: None,
        decode,
    };
    let mut frame = Frame {
        ignore: false,
        tag: false,
        html_rtf: false,
        skip_count: 1,
    };
    let mut stack: Vec<Frame> = Vec::new();
    // The first token of a group says what the group is.
    let mut starts = false;
    let mut starred = false;
    let mut skip = 0_u32;
    while let Some(token) = reader.next() {
        let was_start = std::mem::take(&mut starts);
        let was_starred = std::mem::take(&mut starred);
        let shown = !frame.ignore && (frame.tag || !(html && frame.html_rtf));
        match token {
            Token::Open => {
                stack.push(frame);
                starts = true;
            }
            Token::Close => {
                out.flush();
                if let Some(outer) = stack.pop() {
                    frame = outer;
                }
            }
            Token::Symbol(b'*') if was_start => {
                starred = true;
                starts = true;
            }
            Token::Word(word, param) => {
                if was_start {
                    if word.starts_with("htmltag") && html {
                        frame.tag = true;
                        frame.ignore = false;
                        continue;
                    }
                    if was_starred || SKIPPED.contains(&word) {
                        frame.ignore = true;
                        continue;
                    }
                }
                match word {
                    "ansicpg" => out.codepage = param.and_then(|cp| u32::try_from(cp).ok()),
                    "uc" => {
                        frame.skip_count = param.and_then(|n| u32::try_from(n).ok()).unwrap_or(1)
                    }
                    "htmlrtf" if html => frame.html_rtf = param != Some(0),
                    "u" if shown => {
                        // A UTF-16 unit, written as a signed 16-bit number;
                        // some producers write it unsigned. The low 16 bits
                        // are the same.
                        if let Some(number) = param {
                            let [low, high, ..] = number.to_le_bytes();
                            out.push_unit(u16::from_le_bytes([low, high]));
                        }
                        skip = frame.skip_count;
                    }
                    "par" | "line" | "sect" | "page" if shown => out.push_char('\n'),
                    "tab" if shown => out.push_char('\t'),
                    "lbrace" if shown => out.push_char('{'),
                    "rbrace" if shown => out.push_char('}'),
                    "emdash" if shown => out.push_char('\u{2014}'),
                    "endash" if shown => out.push_char('\u{2013}'),
                    "bullet" if shown => out.push_char('\u{2022}'),
                    _ => {}
                }
            }
            Token::Symbol(symbol) if shown => match symbol {
                b'\\' | b'{' | b'}' => out.push_byte(symbol),
                b'~' => out.push_char('\u{a0}'),
                b'_' => out.push_char('-'),
                b'\n' | b'\r' => out.push_char('\n'),
                _ => {}
            },
            Token::Hex(byte) if shown => {
                if skip > 0 {
                    skip -= 1;
                } else {
                    out.push_byte(byte);
                }
            }
            Token::Byte(byte) if shown => {
                if skip > 0 {
                    skip -= 1;
                } else {
                    out.push_byte(byte);
                }
            }
            Token::Symbol(_) | Token::Hex(_) | Token::Byte(_) => {}
        }
    }
    out.flush();
    out.end_pair();
    out.text
}

/// The text so far, with the bytes of a code page waiting for their
/// decoding (a character may take several), or the first half of a surrogate
/// pair waiting for the second. Only one of the two waits at a time.
struct Output {
    text: String,
    pending: Vec<u8>,
    high: Option<u16>,
    codepage: Option<u32>,
    decode: DecodeCodePage,
}

impl Output {
    fn push_byte(&mut self, byte: u8) {
        self.end_pair();
        self.pending.push(byte);
    }

    fn push_char(&mut self, ch: char) {
        self.end_pair();
        self.flush();
        self.text.push(ch);
    }

    /// Adds a UTF-16 unit: a character outside the BMP comes as two.
    fn push_unit(&mut self, unit: u16) {
        self.flush();
        if (0xD800..=0xDBFF).contains(&unit) {
            self.end_pair();
            self.high = Some(unit);
            return;
        }
        let units = self.high.take().into_iter().chain([unit]);
        self.text.extend(
            char::decode_utf16(units).map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)),
        );
    }

    /// Gives up on the second half of a surrogate pair.
    fn end_pair(&mut self) {
        if self.high.take().is_some() {
            self.text.push(char::REPLACEMENT_CHARACTER);
        }
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        self.text
            .push_str(&(self.decode)(self.codepage, &self.pending));
        self.pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The euro sign aside, Windows-1252 as far as these documents use it.
    fn latin(page: Option<u32>, bytes: &[u8]) -> String {
        assert!(matches!(page, None | Some(1252)));
        bytes.iter().copied().map(char::from).collect()
    }

    fn body(rtf: &[u8]) -> Option<Body> {
        super::body(rtf, latin)
    }

    /// `rtf` as Outlook's compressor writes it, using references into the
    /// dictionary where the text repeats what it already holds.
    fn compress(rtf: &[u8]) -> Vec<u8> {
        let mut dictionary = vec![0_u8; DICTIONARY];
        for (slot, byte) in dictionary.iter_mut().zip(PREBUFFER) {
            *slot = *byte;
        }
        let mut write = PREBUFFER.len();
        let mut filled = PREBUFFER.len();
        let mut body = Vec::new();
        let mut at = 0;
        let mut group: Vec<u8> = Vec::new();
        let mut flags = 0_u8;
        let mut count = 0;
        let flush = |body: &mut Vec<u8>, flags: &mut u8, count: &mut u32, group: &mut Vec<u8>| {
            body.push(*flags);
            body.append(group);
            *flags = 0;
            *count = 0;
        };
        while at < rtf.len() {
            // The longest match among bytes already written, not reaching
            // the write position.
            let mut best = (0_usize, 0_usize);
            for offset in 0..filled.min(DICTIONARY) {
                let distance = (write + DICTIONARY - offset) % DICTIONARY;
                let mut length = 0;
                while length < 17
                    && at + length < rtf.len()
                    && length < distance.max(1)
                    && dictionary[(offset + length) % DICTIONARY] == rtf[at + length]
                {
                    length += 1;
                }
                if length > best.1 {
                    best = (offset, length);
                }
            }
            if best.1 >= 2 {
                flags |= 1 << count;
                group.push(u8::try_from(best.0 >> 4).unwrap());
                group.push(u8::try_from(((best.0 & 0xF) << 4) | (best.1 - 2)).unwrap());
                for step in 0..best.1 {
                    let byte = rtf[at + step];
                    dictionary[write] = byte;
                    write = (write + 1) % DICTIONARY;
                    filled += 1;
                }
                at += best.1;
            } else {
                group.push(rtf[at]);
                dictionary[write] = rtf[at];
                write = (write + 1) % DICTIONARY;
                filled += 1;
                at += 1;
            }
            count += 1;
            if count == 8 {
                flush(&mut body, &mut flags, &mut count, &mut group);
            }
        }
        // The end marker: a reference to the write position.
        flags |= 1 << count;
        group.push(u8::try_from(write >> 4).unwrap());
        group.push(u8::try_from((write & 0xF) << 4).unwrap());
        flush(&mut body, &mut flags, &mut count, &mut group);
        let mut out = Vec::new();
        out.extend_from_slice(&u32::try_from(body.len() + 12).unwrap().to_le_bytes());
        out.extend_from_slice(&u32::try_from(rtf.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&COMPRESSED.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn the_prebuffer_is_207_bytes() {
        assert_eq!(PREBUFFER.len(), 207);
    }

    #[test]
    fn a_compressed_stream_gives_the_rtf_back() {
        let rtf = br"{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0 Arial;}}\pard Hello, Hello, Hello world!\par}";
        let packed = compress(rtf);
        assert!(packed.len() < rtf.len() + HEADER);
        assert_eq!(decompress(&packed).as_deref(), Some(&rtf[..]));
    }

    #[test]
    fn a_long_document_survives_the_dictionary_wrapping_around() {
        let mut rtf = br"{\rtf1\ansi ".to_vec();
        for n in 0..3000 {
            rtf.extend_from_slice(format!("line {n} of text, line {n} again\\par ").as_bytes());
        }
        rtf.push(b'}');
        assert_eq!(decompress(&compress(&rtf)), Some(rtf));
    }

    #[test]
    fn an_uncompressed_stream_is_read_as_it_is() {
        let mut data = Vec::new();
        data.extend_from_slice(&16_u32.to_le_bytes());
        data.extend_from_slice(&5_u32.to_le_bytes());
        data.extend_from_slice(&UNCOMPRESSED.to_le_bytes());
        data.extend_from_slice(&0_u32.to_le_bytes());
        data.extend_from_slice(b"{abc}");
        assert_eq!(decompress(&data).as_deref(), Some(&b"{abc}"[..]));
        assert_eq!(decompress(b"not rtf at all, really"), None);
        assert_eq!(decompress(b""), None);
    }

    #[test]
    fn plain_rtf_gives_its_text() {
        let rtf = br"{\rtf1\ansi\ansicpg1252{\fonttbl{\f0 Arial;}}{\colortbl;\red0\green0\blue0;}{\*\generator Riched20;}\pard First line\par Caf\'e9 \u8364?  \b bold\b0\tab end\par}";
        assert_eq!(
            body(rtf),
            Some(Body::Text("First line\nCafé €  bold\tend".to_owned()))
        );
    }

    #[test]
    fn unicode_escapes_are_utf16_units_signed_or_not() {
        for (escapes, text) in [
            (&br"\u-10179?\u-8704?"[..], "\u{1F600}"),
            (br"\u55357?\u56832?", "\u{1F600}"),
            (br"{\u-10179?}{\u-8704?}", "\u{1F600}"),
            (br"\u38283?", "\u{958B}"),
            (br"\u-27253?", "\u{958B}"),
            // Halves without the other one.
            (br"\u-10179?a", "\u{FFFD}a"),
            (br"\u-10179?", "\u{FFFD}"),
            (br"\u-8704?a", "\u{FFFD}a"),
            (br"\u-10179?\u-10179?\u-8704?", "\u{FFFD}\u{1F600}"),
        ] {
            let mut rtf = br"{\rtf1\ansi\uc1 x".to_vec();
            rtf.extend_from_slice(escapes);
            rtf.push(b'}');
            assert_eq!(body(&rtf), Some(Body::Text(format!("x{text}"))), "{text:?}");
        }
    }

    #[test]
    fn rtf_that_encapsulates_html_gives_the_html() {
        let rtf = br"{\rtf1\ansi\ansicpg1252\fromhtml1 \deff0{\fonttbl{\f0\fswiss Arial;}}{\*\htmltag64}\htmlrtf {\htmlrtf0 {\*\htmltag19 <html>}{\*\htmltag241 <body>}\htmlrtf\par\htmlrtf0 {\*\htmltag64 <p>}Hello \htmlrtf\b \htmlrtf0 {\*\htmltag84 <b>}there{\*\htmltag92 </b>}\htmlrtf\b0 \htmlrtf0 {\*\htmltag84 &amp;} \htmlrtf & \htmlrtf0 caf\'e9{\*\htmltag72 </p>}{\*\htmltag241 </body></html>}}";
        assert_eq!(
            body(rtf),
            Some(Body::Html(
                "<html><body><p>Hello <b>there</b>&amp; café</p></body></html>".to_owned()
            ))
        );
    }

    #[test]
    fn an_rtf_without_words_has_no_body() {
        assert_eq!(body(br"{\rtf1\ansi{\fonttbl{\f0 Arial;}}\pard\par}"), None);
        assert_eq!(body(b""), None);
    }
}
