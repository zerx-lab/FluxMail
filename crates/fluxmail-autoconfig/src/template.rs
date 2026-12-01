use fluxmail_proto::EmailAddress;

/// The parts of an address that autoconfig templates refer to.
pub(crate) struct Identity<'a> {
    address: &'a str,
    local: &'a str,
    domain: &'a str,
}

impl<'a> Identity<'a> {
    pub(crate) fn new(address: &'a EmailAddress) -> Option<Self> {
        let address = address.as_str();
        let (local, domain) = address.rsplit_once('@')?;
        Some(Self {
            address,
            local,
            domain,
        })
    }

    pub(crate) fn address(&self) -> &str {
        self.address
    }

    pub(crate) fn domain(&self) -> &str {
        self.domain
    }
}

/// Replaces `%EMAILADDRESS%`, `%EMAILLOCALPART%` and `%EMAILDOMAIN%`.
pub(crate) fn expand(template: &str, identity: &Identity<'_>) -> String {
    template
        .replace("%EMAILADDRESS%", identity.address)
        .replace("%EMAILLOCALPART%", identity.local)
        .replace("%EMAILDOMAIN%", identity.domain)
}

/// Escapes everything but RFC 3986 unreserved characters.
pub(crate) fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            for nibble in [byte >> 4, byte & 0x0F] {
                if let Some(digit) = char::from_digit(u32::from(nibble), 16) {
                    encoded.push(digit.to_ascii_uppercase());
                }
            }
        }
    }
    encoded
}
