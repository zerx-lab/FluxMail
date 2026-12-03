//! The server's capability lines (RFC 5804 section 1.7).

use fluxmail_engine::SieveCapabilities;

use crate::wire::Token;

/// What the server announced. Capability names are case-insensitive; the
/// ones the client does not know are ignored, as the RFC requires.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Capabilities {
    /// `SASL`: the mechanisms on offer, in upper case. Empty before
    /// STARTTLS on servers that refuse passwords in the clear.
    sasl: Vec<String>,
    /// `STARTTLS`.
    pub(crate) starttls: bool,
    /// `UNAUTHENTICATE`: the server takes the command of that name.
    pub(crate) unauthenticate: bool,
    /// Everything else, which the engine reads: `SIEVE`, `VERSION`,
    /// `MAXREDIRECTS`, `NOTIFY`, `OWNER`, `IMPLEMENTATION`, `LANGUAGE`.
    /// Servers without `VERSION` predate RFC 5804 and lack `RENAMESCRIPT`,
    /// `CHECKSCRIPT` and `NOOP`.
    pub(crate) sieve: SieveCapabilities,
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
            let words = || {
                value
                    .iter()
                    .flat_map(|value| value.split_whitespace())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            let sieve = &mut capabilities.sieve;
            if name.eq_ignore_ascii_case("SASL") {
                capabilities.sasl = words()
                    .iter()
                    .map(|word| word.to_ascii_uppercase())
                    .collect();
            } else if name.eq_ignore_ascii_case("STARTTLS") {
                capabilities.starttls = true;
            } else if name.eq_ignore_ascii_case("UNAUTHENTICATE") {
                capabilities.unauthenticate = true;
            } else if name.eq_ignore_ascii_case("VERSION") {
                sieve.version = Some(value.as_deref().unwrap_or_default().trim().to_owned());
            } else if name.eq_ignore_ascii_case("SIEVE") {
                sieve.extensions = words();
            } else if name.eq_ignore_ascii_case("MAXREDIRECTS") {
                sieve.max_redirects = value.as_deref().and_then(|value| value.trim().parse().ok());
            } else if name.eq_ignore_ascii_case("NOTIFY") {
                sieve.notify = words();
            } else if name.eq_ignore_ascii_case("OWNER") {
                sieve.owner = value.map(|value| value.into_owned());
            } else if name.eq_ignore_ascii_case("IMPLEMENTATION") {
                sieve.implementation = value.map(|value| value.into_owned());
            } else if name.eq_ignore_ascii_case("LANGUAGE") {
                sieve.language = value.map(|value| value.into_owned());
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

    /// Whether the server implements RFC 5804's `VERSION` additions
    /// (`CHECKSCRIPT`, `RENAMESCRIPT`, `NOOP`).
    pub(crate) fn rfc5804(&self) -> bool {
        self.sieve.version.is_some()
    }
}
