//! IMAP URLs (RFC 5092) for the messages of one account: what `CATENATE`
//! (RFC 4469) and `GENURLAUTH` (RFC 4467) take.

use fluxmail_engine::{MessageUrl, RemoteError, UrlAccess};

use crate::error::protocol;
use crate::utf7;

/// Who the session is and where: the authority of the URLs it authorizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Origin {
    /// The account's IMAP user name.
    pub(crate) user: String,
    pub(crate) host: String,
    pub(crate) port: u16,
}

impl Origin {
    /// `user@host[:port]`, the user percent-encoded (`enc-user`). The
    /// default port is left out.
    fn authority(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let port = if matches!(self.port, 143 | 993) {
            String::new()
        } else {
            format!(":{}", self.port)
        };
        format!("{}@{host}{port}", encode(&self.user, false))
    }
}

/// `at` as an IMAP URL path: `/mailbox;UIDVALIDITY=n/;UID=n` with its
/// section and partial range. `utf8` says the session's mailbox names are
/// UTF-8 already (UTF8=ACCEPT); otherwise they are in modified UTF-7, which
/// a URL carries as percent-encoded UTF-8 (RFC 5092 section 8).
pub(crate) fn path(at: &MessageUrl<'_>, utf8: bool) -> Result<String, RemoteError> {
    if at.mailbox.contains(['\0', '\r', '\n']) {
        return Err(protocol(
            "a mailbox name cannot hold a NUL or line break character",
        ));
    }
    let name = if utf8 {
        at.mailbox.to_owned()
    } else {
        utf7::decode(at.mailbox)
    };
    let mut path = format!(
        "/{};UIDVALIDITY={}/;UID={}",
        encode(&name, true),
        at.uid_validity,
        at.uid
    );
    if let Some(section) = at.section {
        if !section
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.')
        {
            return Err(protocol("a section number holds only digits and dots"));
        }
        path.push_str("/;SECTION=");
        path.push_str(section);
    }
    if let Some((offset, length)) = at.partial {
        path.push_str(&format!("/;PARTIAL={offset}.{length}"));
    }
    Ok(path)
}

/// The URL `GENURLAUTH` takes: absolute, ending with the access it gives
/// (`;URLAUTH=submit+user`), without the token.
pub(crate) fn rump(
    origin: &Origin,
    at: &MessageUrl<'_>,
    access: UrlAccess,
    utf8: bool,
) -> Result<String, RemoteError> {
    let access = match access {
        UrlAccess::Submit => "submit",
        UrlAccess::User => "user",
    };
    Ok(format!(
        "imap://{}{};URLAUTH={access}+{}",
        origin.authority(),
        path(at, utf8)?,
        encode(&origin.user, false)
    ))
}

/// `text` percent-encoded for an IMAP URL: what `achar` allows stays; with
/// `mailbox`, so does what `bchar` adds (`:`, `@`, `/`).
fn encode(text: &str, mailbox: bool) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        let plain = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b'&'
                    | b'='
            )
            || (mailbox && matches!(byte, b':' | b'@' | b'/'));
        if plain {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(mailbox: &str) -> MessageUrl<'_> {
        MessageUrl {
            mailbox,
            uid_validity: 7,
            uid: 20,
            section: None,
            partial: None,
        }
    }

    #[test]
    fn a_path_names_the_mailbox_validity_uid_and_section() {
        let at = MessageUrl {
            section: Some("1.2"),
            ..message("INBOX")
        };
        assert_eq!(
            path(&at, false).unwrap(),
            "/INBOX;UIDVALIDITY=7/;UID=20/;SECTION=1.2"
        );
        let at = MessageUrl {
            partial: Some((0, 64)),
            ..message("INBOX")
        };
        assert_eq!(
            path(&at, false).unwrap(),
            "/INBOX;UIDVALIDITY=7/;UID=20/;PARTIAL=0.64"
        );
    }

    #[test]
    fn a_mailbox_name_goes_as_percent_encoded_utf8() {
        // Modified UTF-7 for "Gesendete Elemente/Ärger".
        assert_eq!(
            path(&message("Sent Items/&AMQ-rger"), false).unwrap(),
            "/Sent%20Items/%C3%84rger;UIDVALIDITY=7/;UID=20"
        );
        // A session that enabled UTF8=ACCEPT already has UTF-8 names.
        assert_eq!(
            path(&message("Ärger;x"), true).unwrap(),
            "/%C3%84rger%3Bx;UIDVALIDITY=7/;UID=20"
        );
    }

    #[test]
    fn a_name_that_would_break_the_url_is_refused() {
        assert!(path(&message("a\r\nb"), false).is_err());
        let at = MessageUrl {
            section: Some("1/../2"),
            ..message("INBOX")
        };
        assert!(path(&at, false).is_err());
    }

    #[test]
    fn a_rump_url_names_the_authority_and_the_access() {
        let origin = Origin {
            user: "harry@example.org".to_owned(),
            host: "imap.example.org".to_owned(),
            port: 993,
        };
        assert_eq!(
            rump(&origin, &message("Sent"), UrlAccess::Submit, false).unwrap(),
            "imap://harry%40example.org@imap.example.org/Sent;UIDVALIDITY=7/;UID=20;URLAUTH=submit+harry%40example.org"
        );
        let origin = Origin {
            port: 1143,
            ..origin
        };
        assert_eq!(
            rump(&origin, &message("Sent"), UrlAccess::User, false).unwrap(),
            "imap://harry%40example.org@imap.example.org:1143/Sent;UIDVALIDITY=7/;UID=20;URLAUTH=user+harry%40example.org"
        );
    }
}
