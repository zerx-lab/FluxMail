//! Content-Transfer-Encoding decoding (RFC 2045) for parts the server sent
//! as they are stored, on servers without BINARY.

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use fluxmail_engine::PartEncoding;

/// Mail in the wild pads wrongly or not at all, and ends in stray bits.
const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// The content of a part from its transfer `encoding`. Encodings that are
/// no encoding (`7bit`, `8bit`, `binary`) and ones this does not know pass
/// through.
pub(crate) fn decode(content: &[u8], encoding: PartEncoding) -> Vec<u8> {
    match encoding {
        PartEncoding::Base64 => base64(content),
        PartEncoding::QuotedPrintable => quoted_printable(content),
        PartEncoding::SevenBit
        | PartEncoding::EightBit
        | PartEncoding::Binary
        | PartEncoding::Other => content.to_vec(),
    }
}

/// Base64 with line breaks, whitespace and garbage between the symbols
/// ignored, and a last symbol that cannot form a byte dropped.
fn base64(content: &[u8]) -> Vec<u8> {
    let mut symbols: Vec<u8> = content
        .iter()
        .copied()
        .filter(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
        .collect();
    if symbols.len() % 4 == 1 {
        symbols.pop();
    }
    // The input holds alphabet symbols only, and the length is valid: the
    // lenient engine has nothing left to refuse.
    LENIENT.decode(&symbols).unwrap_or_default()
}

/// Quoted-printable: `=XX` is a byte, `=` before a line break joins the
/// lines, a `=` that starts neither stays as it is.
fn quoted_printable(content: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(content.len());
    let mut at = 0;
    while let Some(&byte) = content.get(at) {
        at += 1;
        if byte != b'=' {
            decoded.push(byte);
            continue;
        }
        let rest = content.get(at..).unwrap_or_default();
        if rest.starts_with(b"\r\n") {
            at += 2;
        } else if rest.starts_with(b"\n") {
            at += 1;
        } else if let Some(value) = rest
            .get(..2)
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        {
            decoded.push(value);
            at += 2;
        } else {
            decoded.push(b'=');
        }
    }
    decoded
}

#[cfg(test)]
mod tests {
    use fluxmail_engine::PartEncoding;

    use super::decode;

    #[test]
    fn base64_ignores_line_breaks_and_padding_trouble() {
        let wrapped = b"SGVsbG8s\r\nIHdvcmxk\r\n";
        assert_eq!(decode(wrapped, PartEncoding::Base64), b"Hello, world");
        // Padding missing, wrong, or extra.
        assert_eq!(decode(b"SGk", PartEncoding::Base64), b"Hi");
        assert_eq!(decode(b"SGk=", PartEncoding::Base64), b"Hi");
        assert_eq!(decode(b"SGk==", PartEncoding::Base64), b"Hi");
        assert_eq!(decode(b"", PartEncoding::Base64), b"");
        // A dangling symbol is dropped.
        assert_eq!(decode(b"SGVsbG8sI", PartEncoding::Base64), b"Hello,");
    }

    #[test]
    fn quoted_printable_decodes_bytes_and_soft_breaks() {
        assert_eq!(
            decode(b"Caf=C3=A9 =3D ok", PartEncoding::QuotedPrintable),
            "Café = ok".as_bytes()
        );
        assert_eq!(
            decode(b"one =\r\ntwo=\nthree", PartEncoding::QuotedPrintable),
            b"one twothree"
        );
        // A `=` that starts nothing stays.
        assert_eq!(
            decode(b"a=zz b=", PartEncoding::QuotedPrintable),
            b"a=zz b="
        );
    }

    #[test]
    fn other_encodings_pass_through() {
        for encoding in [
            PartEncoding::SevenBit,
            PartEncoding::EightBit,
            PartEncoding::Binary,
            PartEncoding::Other,
        ] {
            assert_eq!(decode(b"=41 QQ==", encoding), b"=41 QQ==");
        }
    }
}
