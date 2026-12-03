//! From an LDAP entry to what the engine reads: a name, addresses and
//! certificates (RFC 4519 `cn`, `displayName` and `mail`; RFC 4523
//! `userCertificate`; the `userSMIMECertificate` of S/MIME directories).

use fluxmail_engine::DirectoryRecord;

use crate::message::Entry;

/// Every attribute a search asks for. A server returns an attribute under
/// the description it stores it with, so the certificate attributes are
/// asked for with and without the `;binary` option (RFC 4522); asking for
/// both is allowed and returns each once.
pub(crate) const ATTRIBUTES: [&str; 7] = [
    "cn",
    "displayName",
    "mail",
    "userCertificate;binary",
    "userCertificate",
    "userSMIMECertificate;binary",
    "userSMIMECertificate",
];

/// The attribute type without its options (`userCertificate;binary` is
/// `userCertificate`).
fn base(description: &str) -> &str {
    description
        .split_once(';')
        .map_or(description, |(name, _options)| name)
        .trim()
}

pub(crate) fn record(entry: Entry) -> DirectoryRecord {
    let mut common = String::new();
    let mut display = String::new();
    let mut record = DirectoryRecord::default();
    for (description, values) in entry.attributes {
        let name = base(&description);
        if name.eq_ignore_ascii_case("cn") {
            if common.is_empty()
                && let Some(value) = first_text(&values)
            {
                common = value;
            }
        } else if name.eq_ignore_ascii_case("displayName") {
            if display.is_empty()
                && let Some(value) = first_text(&values)
            {
                display = value;
            }
        } else if name.eq_ignore_ascii_case("mail") {
            for value in &values {
                if let Ok(address) = std::str::from_utf8(value) {
                    let address = address.trim().to_lowercase();
                    if !address.is_empty() && !record.addresses.contains(&address) {
                        record.addresses.push(address);
                    }
                }
            }
        } else if name.eq_ignore_ascii_case("userCertificate")
            || name.eq_ignore_ascii_case("userSMIMECertificate")
        {
            for value in values {
                if !value.is_empty() && !record.certificates.contains(&value) {
                    record.certificates.push(value);
                }
            }
        }
    }
    record.name = if display.is_empty() { common } else { display };
    record
}

fn first_text(values: &[Vec<u8>]) -> Option<String> {
    values
        .iter()
        .filter_map(|value| std::str::from_utf8(value).ok())
        .map(str::trim)
        .find(|text| !text.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(attributes: &[(&str, &[&[u8]])]) -> Entry {
        Entry {
            dn: "cn=x".to_owned(),
            attributes: attributes
                .iter()
                .map(|(name, values)| {
                    (
                        (*name).to_owned(),
                        values.iter().map(|value| value.to_vec()).collect(),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn the_display_name_wins_over_cn_and_options_are_ignored() {
        let record = record(entry(&[
            ("CN", &[b"ada l"]),
            ("displayName", &[b"Ada Lovelace"]),
            ("mail", &[b"Ada@Example.COM", b"ada@example.com", b"ada@work.test"]),
            ("userCertificate;binary", &[&[0x30, 0x01], &[]]),
            ("usercertificate", &[&[0x30, 0x01]]),
            ("userSMIMECertificate", &[&[0x30, 0x02]]),
            ("telephoneNumber", &[b"1"]),
        ]));
        assert_eq!(record.name, "Ada Lovelace");
        assert_eq!(record.addresses, ["ada@example.com", "ada@work.test"]);
        assert_eq!(record.certificates, [vec![0x30, 0x01], vec![0x30, 0x02]]);
    }

    #[test]
    fn without_a_display_name_cn_is_the_name() {
        let record = record(entry(&[("cn", &[b"Ada"])]));
        assert_eq!(record.name, "Ada");
        assert!(record.addresses.is_empty());
        assert!(record.certificates.is_empty());
    }
}
