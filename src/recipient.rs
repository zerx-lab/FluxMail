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

/// For comparing valid outgoing mailboxes, never for display or delivery.
/// Treat an international domain and its ASCII spelling as one destination.
pub(crate) fn mailbox_key(address: &str) -> Option<String> {
    let address = recipient_address(address)?;
    let (local, domain) = address.as_str().rsplit_once('@')?;
    Some(format!(
        "{}@{}",
        local.to_lowercase(),
        idna::domain_to_ascii_strict(domain).ok()?
    ))
}

/// Separators in a pasted list, excluding those inside quotes or angle brackets.
pub(crate) fn delimiters(input: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut quoted = false;
    let mut escaped = false;
    let mut angle = false;
    input.char_indices().filter(move |&(_, ch)| {
        if escaped {
            escaped = false;
        } else if ch == '\\' && quoted {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if !quoted {
            match ch {
                '<' => angle = true,
                '>' => angle = false,
                ',' | ';' | '，' | '；' | '\n' | '\r' if !angle => return true,
                _ => {}
            }
        }
        false
    })
}

pub(crate) fn tokens(input: &str) -> impl Iterator<Item = &str> {
    let mut start = 0;
    delimiters(input)
        .chain(std::iter::once((input.len(), '\0')))
        .filter_map(move |(end, ch)| {
            let token = input.get(start..end).map(str::trim);
            start = end + ch.len_utf8();
            token.filter(|token| !token.is_empty())
        })
}

/// Split a single token. The caller validates the mailbox separately.
pub(crate) fn split_display_address(token: &str) -> Option<(Option<&str>, &str)> {
    let mut quoted = false;
    let mut escaped = false;
    for (index, ch) in token.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if !quoted {
            match ch {
                '<' => {
                    let address = token.get(index + 1..)?.strip_suffix('>')?.trim();
                    let name = token.get(..index)?.trim();
                    let name = name
                        .strip_prefix('"')
                        .and_then(|name| name.strip_suffix('"'))
                        .unwrap_or(name);
                    if name.chars().any(char::is_control) {
                        return None;
                    }
                    return Some(((!name.is_empty()).then_some(name), address));
                }
                '>' => return None,
                _ => {}
            }
        }
    }
    (!quoted).then_some((None, token))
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
    #[test]
    fn visible_aliases_and_international_domains_cannot_duplicate_guests() {
        assert_eq!(
            mailbox_key("Guest@bücher.de").unwrap(),
            mailbox_key("guest@XN--BCHER-KVA.DE").unwrap()
        );
        assert_ne!(
            mailbox_key("sales+east@example.com"),
            mailbox_key("Sales@example.com")
        );
        assert!(mailbox_key("two@example.org, one@example.org").is_none());
    }
}
