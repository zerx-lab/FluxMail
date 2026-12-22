//! What a Web Key Directory provider's confirmation request says
//! (draft-koch-openpgp-webkey-service, section 4.3): the part of the mail
//! that carries it, and the fields of what that part holds once decrypted.

use super::{PARSER, charset_of, decode_charset, entities, mime_type, number};

/// The longest and shortest nonce the draft allows, in octets.
const NONCE_LENGTH: std::ops::RangeInclusive<usize> = 16..=64;

/// The decoded body of the first `application/vnd.gnupg.wks` part of the
/// entity (`application/vnd.gnupg.wkd` for a provider of protocol version 5
/// and later): an armored OpenPGP message, encrypted to the target key.
pub(crate) fn request_part(entity: &[u8]) -> Option<Vec<u8>> {
    let message = PARSER.parse(entity)?;
    let mut parts = Vec::new();
    number(entities(message.root()), "", false, &mut parts);
    parts
        .into_iter()
        .find(|(_, part)| {
            matches!(
                mime_type(part).as_str(),
                "application/vnd.gnupg.wks" | "application/vnd.gnupg.wkd"
            )
        })
        .map(|(_, part)| part.decoded().to_vec())
}

/// The text of the first part of `entity`: what a decrypted request holds.
pub(crate) fn text(entity: &[u8]) -> Option<String> {
    let message = PARSER.parse(entity)?;
    let parts = entities(message.root());
    let part = parts.first()?;
    Some(decode_charset(charset_of(part), &part.decoded()))
}

/// A confirmation request: the provider asks the owner of a published key to
/// prove it holds the key's secret part by sending `nonce` back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfirmationRequest {
    /// The mailbox the response goes to.
    pub sender: String,
    /// The address of the key to publish.
    pub address: String,
    /// The key's fingerprint, uppercase hex without spaces.
    pub fingerprint: String,
    pub nonce: String,
}

/// The request the decrypted text holds; `None` when it is none or lacks a
/// field. Fields are lines of `name: value`; a name the draft does not
/// define, and the MIME header fields the provider may have put before the
/// data, are ignored.
pub(crate) fn confirmation_request(text: &str) -> Option<ConfirmationRequest> {
    let mut kind = None;
    let mut sender = None;
    let mut address = None;
    let mut fingerprint = None;
    let mut nonce = None;
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let slot = match name.trim().to_ascii_lowercase().as_str() {
            "type" => &mut kind,
            "sender" => &mut sender,
            "address" => &mut address,
            "fingerprint" => &mut fingerprint,
            "nonce" => &mut nonce,
            _ => continue,
        };
        slot.get_or_insert_with(|| value.to_owned());
    }
    if !kind?.eq_ignore_ascii_case("confirmation-request") {
        return None;
    }
    let (sender, address) = (sender?, address?);
    let fingerprint: String = fingerprint?
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .to_ascii_uppercase();
    let nonce = nonce?;
    let plain = |text: &str| !text.is_empty() && !text.chars().any(char::is_whitespace);
    (plain(&sender)
        && plain(&address)
        && !fingerprint.is_empty()
        && fingerprint.chars().all(|ch| ch.is_ascii_hexdigit())
        && NONCE_LENGTH.contains(&nonce.len())
        && nonce.chars().all(|ch| ch.is_ascii_alphanumeric()))
    .then_some(ConfirmationRequest {
        sender,
        address,
        fingerprint,
        nonce,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONCE: &str = "f5pscz57zj6fk11wekk8gx4cmrb659a7";

    fn data(extra: &str) -> String {
        format!(
            "{extra}type: confirmation-request\r\nsender: key-submission@example.net\r\naddress: patrice.lumumba@example.net\r\nfingerprint: B21D EAB4F875FB3DA42F1D1D139563682A020D0A\r\nnonce: {NONCE}\r\n"
        )
    }

    #[test]
    fn the_request_is_read_from_the_data_with_or_without_mime_headers() {
        let expected = ConfirmationRequest {
            sender: "key-submission@example.net".to_owned(),
            address: "patrice.lumumba@example.net".to_owned(),
            fingerprint: "B21DEAB4F875FB3DA42F1D1D139563682A020D0A".to_owned(),
            nonce: NONCE.to_owned(),
        };
        assert_eq!(confirmation_request(&data("")), Some(expected.clone()));
        let with_headers = data(
            "Content-Type: application/vnd.gnupg.wks\r\nContent-Transfer-Encoding: 8bit\r\n\r\n",
        );
        assert_eq!(confirmation_request(&with_headers), Some(expected));
    }

    #[test]
    fn data_that_is_no_complete_request_is_refused() {
        let response = data("").replace("confirmation-request", "confirmation-response");
        assert_eq!(confirmation_request(&response), None);
        assert_eq!(
            confirmation_request(&data("").replace("sender: key-submission@example.net\r\n", "")),
            None
        );
        // A nonce of 15 octets, or one with a character a random string of
        // letters and digits has not.
        assert_eq!(
            confirmation_request(&data("").replace(NONCE, "f5pscz57zj6fk11")),
            None
        );
        assert_eq!(
            confirmation_request(&data("").replace(NONCE, "f5pscz57zj6fk11wekk8gx4cmrb659a-")),
            None
        );
        assert_eq!(
            confirmation_request(&data("").replace("B21D", "G21D")),
            None
        );
    }

    #[test]
    fn the_armored_part_is_found_among_the_parts_of_the_signed_content() {
        let entity = b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nThis mail asks you to confirm.\r\n--b\r\nContent-Type: application/vnd.gnupg.wks\r\n\r\n-----BEGIN PGP MESSAGE-----\r\n\r\nAAAA\r\n-----END PGP MESSAGE-----\r\n--b--\r\n";
        let part = request_part(entity).unwrap();
        assert!(part.starts_with(b"-----BEGIN PGP MESSAGE-----"));
        assert_eq!(
            request_part(b"Content-Type: application/vnd.gnupg.wkd\r\n\r\nx"),
            Some(b"x".to_vec())
        );
        assert_eq!(
            request_part(b"Content-Type: text/plain\r\n\r\nnothing here"),
            None
        );
    }
}
