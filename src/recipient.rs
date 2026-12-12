use fluxmail_proto::EmailAddress;

/// Parse a bare outgoing mailbox, including SMTPUTF8 dot-atoms.
pub(crate) fn recipient_address(address: &str) -> Option<EmailAddress> {
    let (local, _) = address.trim().split_once('@')?;
    let valid_local = local.split('.').all(|atom| {
        !atom.is_empty()
            && atom.chars().all(|ch| {
                ch.is_ascii_alphanumeric()
                    || "!#$%&'*+-/=?^_`{|}~".contains(ch)
                    || (!ch.is_ascii()
                        && !ch.is_whitespace()
                        && !ch.is_control()
                        && !matches!(ch, '，' | '；' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            })
    });
    if valid_local {
        EmailAddress::parse(address).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outgoing_mailboxes_preserve_local_spelling_and_normalize_domains() {
        for (raw, expected) in [
            (
                " Ada.O'Neil+work@Example.ORG ",
                "Ada.O'Neil+work@example.org",
            ),
            ("Élodie@EXAMPLE.ORG", "Élodie@example.org"),
        ] {
            assert_eq!(recipient_address(raw).unwrap().as_str(), expected);
        }
    }

    #[test]
    fn outgoing_mailboxes_reject_empty_atoms_and_address_list_syntax() {
        for raw in [
            ".ada@example.org",
            "ada.@example.org",
            "ada..work@example.org",
            "\"ada\"@example.org",
            "ada(comment)@example.org",
            "ada，bob@example.org",
            "ada；bob@example.org",
            "ada@example.org,bob@example.net",
            "a\u{202e}b@example.org",
            "ada@example.org\r\nCc: bob@example.net",
        ] {
            assert!(recipient_address(raw).is_none(), "{raw:?}");
        }
    }
}
