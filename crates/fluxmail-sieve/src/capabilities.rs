//! The server's capability lines (RFC 5804 section 1.7).

use crate::wire::Token;

/// What the server announced that the client acts on. Capability names are
/// case-insensitive; the ones the client does not use are ignored, as the
/// RFC requires.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Capabilities {
    /// `SASL`: the mechanisms on offer, in upper case. Empty before
    /// STARTTLS on servers that refuse passwords in the clear.
    sasl: Vec<String>,
    /// `STARTTLS`.
    pub(crate) starttls: bool,
    /// `VERSION`. Servers without it predate RFC 5804 and lack
    /// `RENAMESCRIPT` and `CHECKSCRIPT`.
    pub(crate) version: bool,
}

impl Capabilities {
    /// Reads the data lines of a capability response: one or two strings
    /// each, the name and its value.
    pub(crate) fn parse(lines: &[Vec<Token>]) -> Self {
        let mut capabilities = Self::default();
        for line in lines {
            let mut strings = line.iter().filter_map(|token| match token {
                Token::Text(bytes) => Some(String::from_utf8_lossy(bytes)),
                _ => None,
            });
            let Some(name) = strings.next() else {
                continue;
            };
            let value = strings.next();
            if name.eq_ignore_ascii_case("SASL") {
                capabilities.sasl = value
                    .iter()
                    .flat_map(|value| value.split_whitespace())
                    .map(str::to_ascii_uppercase)
                    .collect();
            } else if name.eq_ignore_ascii_case("STARTTLS") {
                capabilities.starttls = true;
            } else if name.eq_ignore_ascii_case("VERSION") {
                capabilities.version = true;
            }
        }
        capabilities
    }

    /// Whether the server offers SASL `mechanism`.
    pub(crate) fn offers(&self, mechanism: &str) -> bool {
        self.sasl.iter().any(|offered| offered == mechanism)
    }

    /// The offered mechanisms, for error messages.
    pub(crate) fn mechanisms(&self) -> String {
        if self.sasl.is_empty() {
            "none".to_owned()
        } else {
            self.sasl.join(" ")
        }
    }
}
