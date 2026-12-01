//! IMAP's modified UTF-7 for mailbox names (RFC 3501 section 5.1.3).
//!
//! Printable ASCII stands for itself, `&` opens a run of UTF-16BE code
//! units in base64 (alphabet `A-Za-z0-9+,`, no padding) that `-` closes, and
//! `&-` is a literal `&`.

/// Decodes a mailbox name from the server. A shift sequence that is not
/// valid (bad base64, an odd byte count, a lone surrogate, no closing `-`)
/// stays as it was sent, so a malformed name is shown rather than lost.
pub(crate) fn decode(name: &str) -> String {
    let mut decoded = String::with_capacity(name.len());
    let mut rest = name;
    while let Some((plain, shifted)) = rest.split_once('&') {
        decoded.push_str(plain);
        let Some((encoded, after)) = shifted.split_once('-') else {
            decoded.push('&');
            decoded.push_str(shifted);
            return decoded;
        };
        match decode_run(encoded) {
            Some(text) => decoded.push_str(&text),
            None => {
                decoded.push('&');
                decoded.push_str(encoded);
                decoded.push('-');
            }
        }
        rest = after;
    }
    decoded.push_str(rest);
    decoded
}

/// Encodes a mailbox name for the server: printable ASCII stays, `&` becomes
/// `&-`, and every other run of characters becomes one shift sequence.
pub(crate) fn encode(name: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";
    let symbol = |index: u32| {
        usize::try_from(index & 63)
            .ok()
            .and_then(|index| ALPHABET.get(index))
            .map_or('A', |byte| char::from(*byte))
    };

    let mut encoded = String::with_capacity(name.len());
    let mut run: Vec<u16> = Vec::new();
    let flush = |encoded: &mut String, run: &mut Vec<u16>| {
        if run.is_empty() {
            return;
        }
        encoded.push('&');
        let mut pending: u32 = 0;
        let mut bits: u32 = 0;
        for unit in run.drain(..) {
            for byte in unit.to_be_bytes() {
                pending = (pending << 8) | u32::from(byte);
                bits += 8;
                while bits >= 6 {
                    bits -= 6;
                    encoded.push(symbol(pending >> bits));
                }
                pending &= (1 << bits) - 1;
            }
        }
        if bits > 0 {
            encoded.push(symbol(pending << (6 - bits)));
        }
        encoded.push('-');
    };
    for character in name.chars() {
        if ('\u{20}'..='\u{7e}').contains(&character) {
            flush(&mut encoded, &mut run);
            encoded.push(character);
            if character == '&' {
                encoded.push('-');
            }
        } else {
            let mut units = [0u16; 2];
            run.extend_from_slice(character.encode_utf16(&mut units));
        }
    }
    flush(&mut encoded, &mut run);
    encoded
}

/// The text of one shift sequence's base64 between `&` and `-`.
fn decode_run(encoded: &str) -> Option<String> {
    if encoded.is_empty() {
        return Some(String::from("&"));
    }
    let mut units = Vec::with_capacity(encoded.len());
    // `pending` holds the `bits` bits not yet forming a whole code unit.
    let mut pending: u32 = 0;
    let mut bits: u32 = 0;
    for symbol in encoded.chars() {
        pending = (pending << 6) | sextet(symbol)?;
        bits += 6;
        if bits >= 16 {
            bits -= 16;
            units.push(u16::try_from(pending >> bits).ok()?);
            pending &= (1 << bits) - 1;
        }
    }
    // What is left is the zero padding of the last base64 symbol.
    if bits >= 6 || pending != 0 {
        return None;
    }
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
}

fn sextet(symbol: char) -> Option<u32> {
    let code = u32::from(symbol);
    match symbol {
        'A'..='Z' => Some(code - u32::from('A')),
        'a'..='z' => Some(code - u32::from('a') + 26),
        '0'..='9' => Some(code - u32::from('0') + 52),
        '+' => Some(62),
        ',' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn names_encode_to_what_decoding_undoes() {
        use super::encode;
        for name in [
            "INBOX",
            "Tom & Jerry",
            "已发送",
            "Archive/草稿箱/2024",
            "Café & Thé",
            "\u{1F600} smile",
            "",
        ] {
            assert_eq!(decode(&encode(name)), name, "{name:?}");
        }
        assert_eq!(encode("&"), "&-");
        assert_eq!(encode("已发送"), "&XfJT0ZAB-");
        assert_eq!(encode("\u{1F600}"), "&2D3eAA-");
        assert_eq!(encode("Entwürfe"), "Entw&APw-rfe");
    }

    #[test]
    fn ascii_is_unchanged() {
        assert_eq!(decode("INBOX"), "INBOX");
        assert_eq!(decode("Work/Invoices 2024"), "Work/Invoices 2024");
        assert_eq!(decode(""), "");
    }

    #[test]
    fn ampersand_is_escaped_as_ampersand_dash() {
        assert_eq!(decode("&-"), "&");
        assert_eq!(decode("Tom &- Jerry"), "Tom & Jerry");
    }

    #[test]
    fn chinese_names_decode() {
        assert_eq!(decode("&XfJT0ZAB-"), "已发送");
        assert_eq!(decode("&g0l6P3ux-"), "草稿箱");
        assert_eq!(decode("Archive/&XfJT0ZAB-/2024"), "Archive/已发送/2024");
    }

    #[test]
    fn characters_beyond_the_bmp_use_surrogate_pairs() {
        assert_eq!(decode("&2D3eAA-"), "\u{1F600}");
    }

    #[test]
    fn plain_text_around_runs_is_kept() {
        assert_eq!(decode("Caf&AOk- &- Th&AOk-"), "Café & Thé");
    }

    #[test]
    fn utf8_from_the_server_passes_through() {
        assert_eq!(decode("Entwürfe"), "Entwürfe");
    }

    #[test]
    fn malformed_runs_stay_as_sent() {
        // No closing dash.
        assert_eq!(decode("Draft&XfJT"), "Draft&XfJT");
        // Characters outside the base64 alphabet.
        assert_eq!(decode("a&X!J-b"), "a&X!J-b");
        // An odd number of bytes: one whole unit and a stray byte.
        assert_eq!(decode("&XfJT-"), "&XfJT-");
        // A lone high surrogate.
        assert_eq!(decode("&2D0-"), "&2D0-");
        // Non-zero padding bits.
        assert_eq!(decode("&XfK-"), "&XfK-");
        // A good run after a bad one still decodes.
        assert_eq!(decode("&!-&XfJT0ZAB-"), "&!-已发送");
    }
}
