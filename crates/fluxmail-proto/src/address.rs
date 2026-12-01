use std::fmt;

use serde::{Deserialize, Serialize};

/// An email address in `local@domain` form: trimmed, without whitespace,
/// with its domain lowercased. The local part keeps its case.
///
/// Parsing is deliberately strict about shape and lenient about content:
/// it accepts what a user types into an account form, not every RFC 5322
/// form (quoted local parts and IP literals are rejected).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EmailAddress(String);

/// Why a string is not an [`EmailAddress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    #[error("the address is empty")]
    Empty,
    #[error("the address contains whitespace")]
    Whitespace,
    #[error("the address is longer than {max} bytes", max = EmailAddress::MAX_LEN)]
    TooLong,
    #[error("the address needs exactly one '@'")]
    At,
    #[error("the part before '@' is empty")]
    EmptyLocalPart,
    #[error("the part after '@' is not a domain")]
    InvalidDomain,
}

impl EmailAddress {
    /// The longest address SMTP carries (RFC 5321, path limit minus brackets).
    pub const MAX_LEN: usize = 254;

    pub fn parse(input: &str) -> Result<Self, AddressError> {
        let address = input.trim();
        if address.is_empty() {
            return Err(AddressError::Empty);
        }
        if address.chars().any(char::is_whitespace) {
            return Err(AddressError::Whitespace);
        }
        if address.len() > Self::MAX_LEN {
            return Err(AddressError::TooLong);
        }
        let Some((local, domain)) = address.split_once('@') else {
            return Err(AddressError::At);
        };
        if domain.contains('@') {
            return Err(AddressError::At);
        }
        if local.is_empty() {
            return Err(AddressError::EmptyLocalPart);
        }
        if !is_domain(domain) {
            return Err(AddressError::InvalidDomain);
        }
        Ok(Self(format!("{local}@{}", domain.to_lowercase())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// At least two dot-separated labels of letters, digits and inner hyphens.
fn is_domain(domain: &str) -> bool {
    let mut labels = domain.split('.');
    let valid = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_alphanumeric() || c == '-')
    };
    let first_valid = labels.next().is_some_and(valid);
    let mut rest = labels.peekable();
    first_valid && rest.peek().is_some() && rest.all(valid)
}

impl fmt::Display for EmailAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for EmailAddress {
    type Error = AddressError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<EmailAddress> for String {
    fn from(value: EmailAddress) -> Self {
        value.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_whitespace_and_domain_case() {
        let address = EmailAddress::parse("  Ada.Lovelace@Example.COM ").unwrap();
        assert_eq!(address.as_str(), "Ada.Lovelace@example.com");
    }

    #[test]
    fn accepts_subdomains_and_internationalized_domains() {
        assert!(EmailAddress::parse("ops@mail.eu.example.org").is_ok());
        assert!(EmailAddress::parse("li@例子.中国").is_ok());
    }

    #[test]
    fn rejects_malformed_input() {
        let cases = [
            ("", AddressError::Empty),
            ("   ", AddressError::Empty),
            ("a b@example.com", AddressError::Whitespace),
            ("ada.example.com", AddressError::At),
            ("a@b@example.com", AddressError::At),
            ("@example.com", AddressError::EmptyLocalPart),
            ("ada@localhost", AddressError::InvalidDomain),
            ("ada@example..com", AddressError::InvalidDomain),
            ("ada@-example.com", AddressError::InvalidDomain),
            ("ada@example.com.", AddressError::InvalidDomain),
        ];
        for (input, expected) in cases {
            assert_eq!(EmailAddress::parse(input), Err(expected), "input {input:?}");
        }
    }

    #[test]
    fn rejects_addresses_longer_than_the_smtp_limit() {
        let local = "a".repeat(EmailAddress::MAX_LEN);
        let input = format!("{local}@example.com");
        assert_eq!(EmailAddress::parse(&input), Err(AddressError::TooLong));
    }

    #[test]
    fn deserialization_validates() {
        let parsed: EmailAddress = serde_json::from_str("\"Bob@Example.org\"").unwrap();
        assert_eq!(parsed.as_str(), "Bob@example.org");
        assert!(serde_json::from_str::<EmailAddress>("\"not an address\"").is_err());
    }
}
