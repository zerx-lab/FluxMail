//! From an LDAP entry to what the engine reads: a name, addresses and
//! certificates (RFC 4519 `cn`, `displayName` and `mail`; RFC 4523
//! `userCertificate`; the `userSMIMECertificate` of S/MIME directories).

use fluxmail_engine::DirectoryRecord;

use crate::ber::{Reader, SEQUENCE};
use crate::message::Entry;

/// The attributes every search asks for. A server returns an attribute under
/// the description it stores it with, so the certificate attributes are
/// asked for with and without the `;binary` option (RFC 4522); asking for
/// both is allowed and returns each once.
const ATTRIBUTES: [&str; 7] = [
    "cn",
    "displayName",
    "mail",
    "userCertificate;binary",
    "userCertificate",
    "userSMIMECertificate;binary",
    "userSMIMECertificate",
];

/// What a search asks for: the defaults and then `extra`, without the ones
/// the defaults have already.
pub(crate) fn requested(extra: &[String]) -> Vec<String> {
    let mut attributes: Vec<String> = ATTRIBUTES.iter().map(|name| (*name).to_owned()).collect();
    for attribute in extra {
        if !attributes
            .iter()
            .any(|known| known.eq_ignore_ascii_case(attribute))
        {
            attributes.push(attribute.clone());
        }
    }
    attributes
}

/// The attribute type without its options (`userCertificate;binary` is
/// `userCertificate`).
fn base(description: &str) -> &str {
    description
        .split_once(';')
        .map_or(description, |(name, _options)| name)
        .trim()
}

/// The record an `entry` is. The values of an attribute in `extra` (asked
/// for besides the defaults) are read by what they look like: an e-mail
/// address (`proxyAddresses` keeps them as `smtp:ada@example.com`) is an
/// address of the entry, a DER `SEQUENCE` is a certificate, and anything else
/// is ignored.
pub(crate) fn record(entry: Entry, extra: &[String]) -> DirectoryRecord {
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
        } else if extra
            .iter()
            .any(|asked| base(asked).eq_ignore_ascii_case(name))
        {
            for value in values {
                if is_der_sequence(&value) {
                    if !record.certificates.contains(&value) {
                        record.certificates.push(value);
                    }
                } else if let Some(address) = address_of(&value)
                    && !record.addresses.contains(&address)
                {
                    record.addresses.push(address);
                }
            }
        }
    }
    record.name = if display.is_empty() { common } else { display };
    record
}

/// Whether `value` is one DER `SEQUENCE` and nothing else, as every X.509
/// certificate and PKCS #7 structure is.
fn is_der_sequence(value: &[u8]) -> bool {
    let mut reader = Reader::new(value);
    reader.expect(SEQUENCE).is_ok() && reader.is_empty()
}

/// The address a text value holds, lowercase: `ada@example.com` with an
/// optional `smtp:` prefix (any case), and no spaces or second `@`.
fn address_of(value: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(value).ok()?.trim();
    let text = match text.get(..5) {
        Some(prefix) if prefix.eq_ignore_ascii_case("smtp:") => text.get(5..)?,
        _ => text,
    };
    let (local, domain) = text.split_once('@')?;
    let plain = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|ch| !ch.is_whitespace() && !ch.is_control())
    };
    (plain(local) && plain(domain) && !domain.contains('@')).then(|| text.to_lowercase())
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
        let record = record(
            entry(&[
                ("CN", &[b"ada l"]),
                ("displayName", &[b"Ada Lovelace"]),
                (
                    "mail",
                    &[b"Ada@Example.COM", b"ada@example.com", b"ada@work.test"],
                ),
                ("userCertificate;binary", &[&[0x30, 0x01], &[]]),
                ("usercertificate", &[&[0x30, 0x01]]),
                ("userSMIMECertificate", &[&[0x30, 0x02]]),
                ("telephoneNumber", &[b"1"]),
            ]),
            &[],
        );
        assert_eq!(record.name, "Ada Lovelace");
        assert_eq!(record.addresses, ["ada@example.com", "ada@work.test"]);
        assert_eq!(record.certificates, [vec![0x30, 0x01], vec![0x30, 0x02]]);
    }

    #[test]
    fn without_a_display_name_cn_is_the_name() {
        let record = record(entry(&[("cn", &[b"Ada"])]), &[]);
        assert_eq!(record.name, "Ada");
        assert!(record.addresses.is_empty());
        assert!(record.certificates.is_empty());
    }

    #[test]
    fn extra_attributes_give_addresses_and_certificates_by_their_form() {
        let extra = ["proxyAddresses".to_owned(), "userCert;binary".to_owned()];
        let certificate = vec![0x30, 0x03, 0x02, 0x01, 0x01];
        let record = record(
            entry(&[
                ("mail", &[b"ada@example.com"]),
                (
                    "PROXYADDRESSES",
                    &[
                        b"SMTP:Ada@Corp.example",
                        b"smtp:ada@example.com",
                        b"x500:C=US;A= ;P=Corp",
                        b"two words@example.com",
                        b"a@b@c",
                    ],
                ),
                ("userCert", &[&certificate, &[0x30, 0x05, 0x01]]),
                // Not asked for, so not read.
                ("description", &[b"mail me@elsewhere.example"]),
                ("otherMailbox", &[b"third@example.com"]),
            ]),
            &extra,
        );
        assert_eq!(record.addresses, ["ada@example.com", "ada@corp.example"]);
        assert_eq!(record.certificates, [certificate]);
    }

    #[test]
    fn the_defaults_come_first_and_extras_are_not_asked_twice() {
        let asked = requested(&["proxyAddresses".to_owned(), "USERCERTIFICATE".to_owned()]);
        assert_eq!(asked.len(), ATTRIBUTES.len() + 1);
        assert_eq!(asked.first().map(String::as_str), Some("cn"));
        assert_eq!(asked.last().map(String::as_str), Some("proxyAddresses"));
    }
}
