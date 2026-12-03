//! Header protection (RFC 9788) on the receiving side: what the headers
//! inside a signed or encrypted payload say, and whether to believe them.

use fluxmail_proto::{MessageSecurity, ProtectedHeaders, SignatureStatus};
use mail_parser::DateTime;

use super::{PARSER, correspondents, ids};

/// What the root of the payload says about its headers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Declared {
    /// `hp="clear"`: signed, with the headers.
    Clear,
    /// `hp="cipher"`: encrypted, with the headers.
    Cipher,
    /// `protected-headers="v1"`, which drafts before RFC 9788 used: the
    /// headers are signed, and encrypted when the message was.
    Legacy,
}

/// The headers the payload `entity` (what a crypto layer opened) carries
/// for the message, to stand in for the outer ones. `outer_from` is the
/// address of the message's own `From`, `security` how the layer found the
/// message.
///
/// `None` when the payload declares no header protection, or when the
/// message is only signed and the signature does not hold: its headers are
/// no better than the outer ones then. When the inner `From` names another
/// address than the outer one (RFC 9788 section 4.4), `from` stays empty and
/// `from_mismatch` is set; a message that is only signed then keeps no inner
/// header at all, as nothing proves a stranger may speak through it.
pub(crate) fn protected_headers(
    entity: &[u8],
    outer_from: Option<&str>,
    security: &MessageSecurity,
) -> Option<ProtectedHeaders> {
    let message = PARSER.parse_headers(entity)?;
    let kind = message.content_type()?;
    let declared = match kind.attribute("hp") {
        Some(value) if value.eq_ignore_ascii_case("cipher") => Declared::Cipher,
        Some(value) if value.eq_ignore_ascii_case("clear") => Declared::Clear,
        _ if kind
            .attribute("protected-headers")
            .is_some_and(|value| value.eq_ignore_ascii_case("v1")) =>
        {
            Declared::Legacy
        }
        _ => return None,
    };
    // `hp="cipher"` says what the composer meant: it is encrypted only when
    // a layer encrypted it.
    let encrypted = security.decrypted && declared != Declared::Clear;
    if !encrypted
        && !security
            .signature
            .as_ref()
            .is_some_and(|signature| verifies(signature.status))
    {
        return None;
    }
    let from = message.from().and_then(|list| correspondents(list).next());
    let from_mismatch = from.as_ref().is_some_and(|inner| {
        outer_from.is_none_or(|outer| !inner.address.trim().eq_ignore_ascii_case(outer.trim()))
    });
    if from_mismatch && !encrypted {
        return Some(ProtectedHeaders {
            from_mismatch,
            ..ProtectedHeaders::default()
        });
    }
    Some(ProtectedHeaders {
        encrypted,
        subject: message.subject().map(|subject| subject.trim().to_owned()),
        from: from.filter(|_| !from_mismatch),
        from_mismatch,
        to: message.all_to().flat_map(correspondents).collect(),
        cc: message.all_cc().flat_map(correspondents).collect(),
        reply_to: message
            .reply_to()
            .map(|list| correspondents(list).collect())
            .unwrap_or_default(),
        date: message
            .date()
            .filter(DateTime::is_valid)
            .map(|date| date.to_timestamp()),
        message_id: message.message_id().map(str::to_owned),
        in_reply_to: ids(message.in_reply_to()),
        references: ids(message.references()),
    })
}

/// The signature was checked and holds: the content is what the signer
/// signed, whether or not the person trusts the signer.
const fn verifies(status: SignatureStatus) -> bool {
    matches!(
        status,
        SignatureStatus::Valid
            | SignatureStatus::Untrusted
            | SignatureStatus::Unverified
            | SignatureStatus::Revoked
    )
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{Correspondent, CryptoScheme, Signature};

    use super::*;

    fn person(name: Option<&str>, address: &str) -> Correspondent {
        Correspondent {
            name: name.map(str::to_owned),
            address: address.to_owned(),
        }
    }

    fn security(decrypted: bool, signature: Option<SignatureStatus>) -> MessageSecurity {
        MessageSecurity {
            scheme: CryptoScheme::OpenPgp,
            encrypted: decrypted,
            decrypted,
            signature: signature.map(|status| Signature {
                status,
                signer: None,
                fingerprint: None,
                note: None,
            }),
        }
    }

    fn payload(content_type: &str, from: &str) -> Vec<u8> {
        format!(
            "Content-Type: {content_type}\r\n\
             Subject: Plans\r\n\
             From: {from}\r\n\
             To: Ada <ada@example.org>, cc-less@example.org\r\n\
             Cc: team@example.org\r\n\
             Reply-To: replies@example.org\r\n\
             Date: Mon, 01 Dec 2025 08:30:00 +0000\r\n\
             Message-ID: <m1@example.org>\r\n\
             In-Reply-To: <m0@example.org>\r\n\
             References: <m-1@example.org> <m0@example.org>\r\n\
             \r\n\
             body\r\n"
        )
        .into_bytes()
    }

    const BOB: &str = "Bob <bob@example.org>";

    #[test]
    fn an_encrypted_payload_gives_every_header_it_has() {
        let entity = payload("text/plain; hp=\"cipher\"", BOB);
        let found =
            protected_headers(&entity, Some("bob@example.org"), &security(true, None)).unwrap();
        assert_eq!(
            found,
            ProtectedHeaders {
                encrypted: true,
                subject: Some("Plans".to_owned()),
                from: Some(person(Some("Bob"), "bob@example.org")),
                from_mismatch: false,
                to: vec![
                    person(Some("Ada"), "ada@example.org"),
                    person(None, "cc-less@example.org"),
                ],
                cc: vec![person(None, "team@example.org")],
                reply_to: vec![person(None, "replies@example.org")],
                date: Some(1_764_577_800),
                message_id: Some("m1@example.org".to_owned()),
                in_reply_to: vec!["m0@example.org".to_owned()],
                references: vec!["m-1@example.org".to_owned(), "m0@example.org".to_owned()],
            }
        );
    }

    #[test]
    fn the_legacy_parameter_counts_and_is_encrypted_only_when_a_layer_was() {
        let entity = payload("text/plain; protected-headers=\"v1\"", BOB);
        let outer = Some("BOB@example.org");
        let encrypted = protected_headers(&entity, outer, &security(true, None)).unwrap();
        assert!(encrypted.encrypted);
        assert_eq!(encrypted.subject.as_deref(), Some("Plans"));
        let signed = protected_headers(
            &entity,
            outer,
            &security(false, Some(SignatureStatus::Valid)),
        )
        .unwrap();
        assert!(!signed.encrypted);
        assert_eq!(signed.subject.as_deref(), Some("Plans"));
    }

    #[test]
    fn a_payload_without_the_parameter_has_no_protected_headers() {
        let entity = payload("text/plain; charset=\"utf-8\"", BOB);
        let valid = security(true, Some(SignatureStatus::Valid));
        assert_eq!(
            protected_headers(&entity, Some("bob@example.org"), &valid),
            None
        );
        let other = payload("text/plain; protected-headers=\"v2\"", BOB);
        assert_eq!(
            protected_headers(&other, Some("bob@example.org"), &valid),
            None
        );
    }

    #[test]
    fn cipher_is_the_composers_wish_not_proof_of_encryption() {
        let entity = payload("text/plain; hp=\"cipher\"", BOB);
        let outer = Some("bob@example.org");
        // Signed, but no layer encrypted it: the headers are signed only.
        let signed = security(false, Some(SignatureStatus::Valid));
        assert!(
            !protected_headers(&entity, outer, &signed)
                .unwrap()
                .encrypted
        );
        // `clear` on a message that was encrypted afterwards: signed only.
        let clear = payload("text/plain; hp=\"clear\"", BOB);
        let both = security(true, Some(SignatureStatus::Unverified));
        assert!(!protected_headers(&clear, outer, &both).unwrap().encrypted);
        // An unsigned, unencrypted payload proves nothing.
        assert_eq!(
            protected_headers(&entity, outer, &security(false, None)),
            None
        );
    }

    #[test]
    fn a_signature_that_does_not_hold_leaves_the_outer_headers() {
        let entity = payload("text/plain; hp=\"clear\"", BOB);
        let outer = Some("bob@example.org");
        for status in [
            SignatureStatus::Invalid,
            SignatureStatus::UnknownKey,
            SignatureStatus::Unsupported,
        ] {
            assert_eq!(
                protected_headers(&entity, outer, &security(false, Some(status))),
                None,
                "{status:?}"
            );
        }
        for status in [
            SignatureStatus::Valid,
            SignatureStatus::Untrusted,
            SignatureStatus::Unverified,
            SignatureStatus::Revoked,
        ] {
            assert!(
                protected_headers(&entity, outer, &security(false, Some(status))).is_some(),
                "{status:?}"
            );
        }
    }

    #[test]
    fn a_signed_payload_from_another_address_is_ignored_and_marked() {
        let entity = payload("text/plain; hp=\"clear\"", "Mallory <mallory@example.net>");
        let signed = security(false, Some(SignatureStatus::Valid));
        for outer in [Some("bob@example.org"), None] {
            assert_eq!(
                protected_headers(&entity, outer, &signed),
                Some(ProtectedHeaders {
                    from_mismatch: true,
                    ..ProtectedHeaders::default()
                })
            );
        }
    }

    #[test]
    fn an_encrypted_payload_from_another_address_keeps_all_but_its_from() {
        let entity = payload("text/plain; hp=\"cipher\"", "Mallory <mallory@example.net>");
        let found =
            protected_headers(&entity, Some("bob@example.org"), &security(true, None)).unwrap();
        assert!(found.encrypted && found.from_mismatch);
        assert_eq!(found.from, None);
        assert_eq!(found.subject.as_deref(), Some("Plans"));
        assert_eq!(found.to.len(), 2);
    }

    #[test]
    fn a_payload_that_has_no_from_does_not_mismatch() {
        let entity = b"Content-Type: text/plain; hp=\"cipher\"\r\nSubject: Plans\r\n\r\nbody\r\n";
        let found =
            protected_headers(entity, Some("bob@example.org"), &security(true, None)).unwrap();
        assert!(!found.from_mismatch);
        assert_eq!(found.from, None);
        assert_eq!(found.subject.as_deref(), Some("Plans"));
        assert_eq!(found.date, None);
        assert!(found.to.is_empty() && found.references.is_empty());
    }
}
