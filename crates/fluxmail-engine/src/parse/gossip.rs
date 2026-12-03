//! What a received message says about Autocrypt gossip (Autocrypt Level 1,
//! section 2.3): who it was addressed to, and the `Autocrypt-Gossip` header
//! fields its encrypted payload carries.

use mail_parser::HeaderName;

use super::{PARSER, correspondents, unfolded};

/// The addresses in `To` and `Cc` of the message's header block, lowercase.
/// Gossip about anybody else is ignored.
pub(crate) fn recipients(raw: &[u8]) -> Vec<String> {
    let Some(message) = PARSER.parse_headers(raw) else {
        return Vec::new();
    };
    message
        .all_to()
        .chain(message.all_cc())
        .flat_map(correspondents)
        .map(|person| person.address.to_lowercase())
        .collect()
}

/// The values of the `Autocrypt-Gossip` header fields at the top of the
/// entity, unfolded.
pub(crate) fn headers(entity: &[u8]) -> Vec<String> {
    let Some(message) = PARSER.parse_headers(entity) else {
        return Vec::new();
    };
    message
        .headers()
        .iter()
        .filter(|header| {
            matches!(header.name(), HeaderName::Other(name) if name.eq_ignore_ascii_case("Autocrypt-Gossip"))
        })
        .map(|header| unfolded(header.raw_value()))
        .filter(|value| !value.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipients_are_the_to_and_cc_addresses() {
        let raw = b"From: ada@example.com\r\nTo: Bob <Bob@Example.com>, carol@example.com\r\nCc: dave@example.com\r\nBcc: eve@example.com\r\n\r\nbody";
        assert_eq!(
            recipients(raw),
            ["bob@example.com", "carol@example.com", "dave@example.com"]
        );
        assert!(recipients(b"Subject: none\r\n\r\n").is_empty());
    }

    #[test]
    fn gossip_headers_are_read_unfolded_whatever_their_case() {
        let entity = b"Autocrypt-Gossip: addr=bob@example.com;\r\n keydata=AAAA\r\n BBBB\r\nautocrypt-gossip: addr=carol@example.com; keydata=CCCC\r\nAutocrypt: addr=ada@example.com; keydata=DDDD\r\nContent-Type: text/plain\r\n\r\nAutocrypt-Gossip: addr=eve@example.com; keydata=EEEE\r\n";
        assert_eq!(
            headers(entity),
            [
                "addr=bob@example.com; keydata=AAAA BBBB",
                "addr=carol@example.com; keydata=CCCC"
            ]
        );
    }
}
