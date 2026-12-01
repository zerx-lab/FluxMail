//! Initial client responses of the SASL mechanisms every protocol crate
//! offers (IMAP, POP3, SMTP, ManageSieve). Each returns the raw response;
//! the protocol base64-encodes it.

/// `PLAIN` (RFC 4616): `authzid NUL authcid NUL password`. An empty
/// `authzid` acts as `authcid`.
pub fn plain(authzid: &str, username: &str, password: &str) -> Vec<u8> {
    let mut response = Vec::with_capacity(authzid.len() + username.len() + password.len() + 2);
    response.extend_from_slice(authzid.as_bytes());
    response.push(0);
    response.extend_from_slice(username.as_bytes());
    response.push(0);
    response.extend_from_slice(password.as_bytes());
    response
}

/// `XOAUTH2` (Google, Microsoft, Yahoo):
/// `user=<user>^Aauth=Bearer <token>^A^A`.
pub fn xoauth2(username: &str, token: &str) -> Vec<u8> {
    format!("user={username}\x01auth=Bearer {token}\x01\x01").into_bytes()
}

/// `OAUTHBEARER` (RFC 7628): a GS2 header naming the user, then the host,
/// port and bearer token.
pub fn oauthbearer(username: &str, host: &str, port: u16, token: &str) -> Vec<u8> {
    format!(
        "n,a={},\x01host={host}\x01port={port}\x01auth=Bearer {token}\x01\x01",
        sasl_name(username)
    )
    .into_bytes()
}

/// A GS2 `saslname` (RFC 5801): `,` and `=` escaped.
fn sasl_name(name: &str) -> String {
    let mut escaped = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            ',' => escaped.push_str("=2C"),
            '=' => escaped.push_str("=3D"),
            _ => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_separates_with_nul() {
        assert_eq!(plain("", "ada", "pw"), b"\0ada\0pw");
        assert_eq!(plain("admin", "ada", "pw"), b"admin\0ada\0pw");
    }

    #[test]
    fn xoauth2_matches_the_documented_format() {
        assert_eq!(
            xoauth2("someuser@example.com", "ya29.vF9dft4qmTc2Nvb3RlckBhdHRhdmlzdGEuY29tCg"),
            b"user=someuser@example.com\x01auth=Bearer ya29.vF9dft4qmTc2Nvb3RlckBhdHRhdmlzdGEuY29tCg\x01\x01"
        );
    }

    #[test]
    fn oauthbearer_matches_rfc_7628_and_escapes_the_name() {
        assert_eq!(
            oauthbearer("user@example.com", "server.example.com", 143, "vF9dft4qmTc2Nvb3RlckBhbHRhdmlzdGEuY29tCg=="),
            b"n,a=user@example.com,\x01host=server.example.com\x01port=143\x01auth=Bearer vF9dft4qmTc2Nvb3RlckBhbHRhdmlzdGEuY29tCg==\x01\x01"
        );
        assert!(oauthbearer("a,b=c", "h", 1, "t").starts_with(b"n,a=a=2Cb=3Dc,"));
    }
}
