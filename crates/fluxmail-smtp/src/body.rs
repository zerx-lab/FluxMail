//! The message as it goes on the wire: line ends made canonical, 8-bit
//! content noticed, the lines that start with a dot stuffed (RFC 5321
//! section 4.5.2).

use std::borrow::Cow;
use std::io::{self, Write};

/// The longest line of text RFC 5322 section 2.1.1 allows, in bytes, line
/// break not counted.
const LINE_LIMIT: usize = 998;

/// A message ready to send. Messages from the engine's composer already
/// have CRLF line ends, and then this borrows the bytes it is given; text
/// from elsewhere gets one corrected copy.
pub(crate) struct Body<'a> {
    bytes: Cow<'a, [u8]>,
    eight_bit: bool,
    nul: bool,
    long_line: bool,
}

impl<'a> Body<'a> {
    /// Prepares `message`: every line break becomes CRLF, so that a bare
    /// LF or CR can neither be refused by a strict server nor hide an end
    /// of data from a lenient one ("SMTP smuggling").
    pub(crate) fn new(message: &'a [u8]) -> Self {
        let mut eight_bit = false;
        let mut nul = false;
        let mut long_line = false;
        let mut line = 0_usize;
        let mut canonical = true;
        let mut previous = 0_u8;
        for &byte in message {
            eight_bit |= byte >= 0x80;
            nul |= byte == 0;
            line = if matches!(byte, b'\r' | b'\n') {
                0
            } else {
                line.saturating_add(1)
            };
            long_line |= line > LINE_LIMIT;
            // An LF must follow a CR, and a CR must be followed by an LF.
            canonical &= match byte {
                b'\n' => previous == b'\r',
                _ => previous != b'\r',
            };
            previous = byte;
        }
        canonical &= previous != b'\r';
        // A NUL requires BINARYMIME, for which CR and LF in binary parts
        // are bytes, not necessarily line breaks. Do not transform them.
        let bytes = if canonical || nul {
            Cow::Borrowed(message)
        } else {
            Cow::Owned(with_crlf(message))
        };
        Self {
            bytes,
            eight_bit,
            nul,
            long_line,
        }
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Whether any byte is outside ASCII.
    pub(crate) fn is_eight_bit(&self) -> bool {
        self.eight_bit
    }

    /// Whether a top-level header uses internationalized text rather than
    /// RFC 2047 encoded words. The body alone can use 8BITMIME.
    pub(crate) fn has_utf8_headers(&self) -> bool {
        self.eight_bit
            && self
                .bytes
                .windows(4)
                .position(|part| part == b"\r\n\r\n")
                .and_then(|end| self.bytes.get(..end))
                .is_some_and(|headers| !headers.is_ascii())
    }

    /// Whether a NUL byte is in the message, which only BINARYMIME carries.
    pub(crate) fn has_nul(&self) -> bool {
        self.nul
    }

    /// Whether the message is not text as SMTP knows it: it has a NUL byte
    /// or a line over 998 bytes.
    pub(crate) fn is_binary(&self) -> bool {
        self.nul || self.long_line
    }

    /// Writes the message as the text of a `DATA` command: a dot that
    /// starts a line is doubled. The message is not copied: the stretches
    /// between dots go to `out` as they are. Until the
    /// [end of data](Self::end_of_data) follows, the server does not have
    /// the message.
    pub(crate) fn write_text(&self, out: &mut impl Write) -> io::Result<()> {
        let mut rest = self.as_bytes();
        // The message's first line has no line break before it, and still
        // must not start with a lone dot.
        if rest.first() == Some(&b'.') {
            out.write_all(b".")?;
        }
        while let Some(at) = rest.windows(2).position(|pair| pair == b"\n.") {
            // `at + 1` is the dot: everything up to it goes out, then one
            // extra dot; the dot itself is the start of the rest.
            let Some((through_break, tail)) = rest.split_at_checked(at + 1) else {
                break;
            };
            out.write_all(through_break)?;
            out.write_all(b".")?;
            rest = tail;
        }
        out.write_all(rest)
    }

    /// What ends the text of a `DATA` command: `.` on a line of its own.
    pub(crate) fn end_of_data(&self) -> &'static [u8] {
        if self.bytes.ends_with(b"\r\n") {
            b".\r\n"
        } else {
            b"\r\n.\r\n"
        }
    }
}

/// `message` with every lone CR and lone LF made a CRLF.
fn with_crlf(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len().saturating_add(message.len() / 32));
    let mut bytes = message.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\r' => {
                if bytes.peek() == Some(&b'\n') {
                    bytes.next();
                }
                out.extend_from_slice(b"\r\n");
            }
            b'\n' => out.extend_from_slice(b"\r\n"),
            _ => out.push(byte),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(message: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let body = Body::new(message);
        body.write_text(&mut out).unwrap();
        out.extend_from_slice(body.end_of_data());
        out
    }

    #[test]
    fn canonical_text_is_borrowed_and_other_text_is_corrected() {
        let canonical = Body::new(b"a\r\nb\r\n");
        assert!(matches!(canonical.bytes, Cow::Borrowed(_)));
        for (bare, fixed) in [
            (&b"a\nb\n"[..], &b"a\r\nb\r\n"[..]),
            (b"a\rb", b"a\r\nb"),
            (b"a\r\r\nb", b"a\r\n\r\nb"),
            (b"a\r\n\nb\r", b"a\r\n\r\nb\r\n"),
            (b"\n", b"\r\n"),
        ] {
            let body = Body::new(bare);
            assert!(matches!(body.bytes, Cow::Owned(_)), "{bare:?}");
            assert_eq!(body.as_bytes(), fixed, "{bare:?}");
        }
    }

    #[test]
    fn eight_bit_content_is_noticed() {
        assert!(!Body::new(b"plain ascii\r\n").is_eight_bit());
        assert!(Body::new("caf\u{e9}\r\n".as_bytes()).is_eight_bit());
        assert!(Body::new(&[b'a', 0x80, b'\r', b'\n']).is_eight_bit());
    }

    #[test]
    fn nul_bytes_and_over_long_lines_are_binary() {
        assert!(!Body::new(b"plain\r\ntext\r\n").is_binary());
        let nul = Body::new(b"a\0b\r\n");
        assert!(nul.has_nul() && nul.is_binary());
        let at_limit = [vec![b'x'; 998], b"\r\n".to_vec()].concat();
        assert!(!Body::new(&at_limit).is_binary());
        let over = [vec![b'x'; 999], b"\r\n".to_vec()].concat();
        let over = Body::new(&over);
        assert!(over.is_binary() && !over.has_nul());
        // The length counts per line, not for the whole message.
        let many = [at_limit.clone(), at_limit].concat();
        assert!(!Body::new(&many).is_binary());
    }

    #[test]
    fn dots_that_start_a_line_are_doubled() {
        assert_eq!(
            data(b"Subject: x\r\n\r\n.hidden\r\n..two\r\nmid.dle\r\n.\r\nend\r\n"),
            b"Subject: x\r\n\r\n..hidden\r\n...two\r\nmid.dle\r\n..\r\nend\r\n.\r\n"
        );
    }

    #[test]
    fn a_dot_that_opens_the_message_is_doubled() {
        assert_eq!(data(b".first\r\nsecond\r\n"), b"..first\r\nsecond\r\n.\r\n");
    }

    #[test]
    fn the_end_of_data_follows_the_last_line_break() {
        assert_eq!(data(b"a\r\n"), b"a\r\n.\r\n");
        assert_eq!(data(b"a"), b"a\r\n.\r\n");
        assert_eq!(data(b""), b"\r\n.\r\n");
    }

    #[test]
    fn a_dot_after_a_bare_line_break_cannot_end_the_data() {
        // The smuggling shape: LF dot CRLF. After correction it is stuffed.
        assert_eq!(data(b"a\n.\r\nb"), b"a\r\n..\r\nb\r\n.\r\n");
        assert_eq!(data(b"a\r.\r\nb"), b"a\r\n..\r\nb\r\n.\r\n");
    }

    #[test]
    fn a_dot_ending_the_text_is_kept() {
        assert_eq!(data(b"end.\r\n"), b"end.\r\n.\r\n");
        assert_eq!(data(b"a\r\n."), b"a\r\n..\r\n.\r\n");
    }
}
