//! What a server's `EHLO` reply says it can do (RFC 5321 section 4.1.1.1).

use fluxmail_engine::SubmissionFeatures;

use crate::reply::Reply;

/// The extensions of one server, as far as the session uses them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Capabilities {
    pub(crate) starttls: bool,
    pub(crate) pipelining: bool,
    pub(crate) eight_bit_mime: bool,
    pub(crate) smtp_utf8: bool,
    pub(crate) dsn: bool,
    pub(crate) chunking: bool,
    /// `Some(0)`: `SIZE` is offered with no limit stated.
    pub(crate) size: Option<u64>,
    pub(crate) auth: AuthMechanisms,
}

/// The SASL mechanisms the server offers that a session can speak.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AuthMechanisms {
    /// The server lists `AUTH`, with mechanisms the session knows or not.
    pub(crate) advertised: bool,
    pub(crate) plain: bool,
    pub(crate) login: bool,
    pub(crate) xoauth2: bool,
    pub(crate) oauthbearer: bool,
}

impl AuthMechanisms {
    fn add(&mut self, name: &str) {
        let known = [
            ("PLAIN", &mut self.plain),
            ("LOGIN", &mut self.login),
            ("XOAUTH2", &mut self.xoauth2),
            ("OAUTHBEARER", &mut self.oauthbearer),
        ];
        for (mechanism, offered) in known {
            if name.eq_ignore_ascii_case(mechanism) {
                *offered = true;
            }
        }
    }

    /// The offered mechanisms, for an error message.
    pub(crate) fn names(&self) -> String {
        let all = [
            ("PLAIN", self.plain),
            ("LOGIN", self.login),
            ("XOAUTH2", self.xoauth2),
            ("OAUTHBEARER", self.oauthbearer),
        ];
        let names: Vec<&str> = all
            .into_iter()
            .filter_map(|(name, offered)| offered.then_some(name))
            .collect();
        if names.is_empty() {
            "none it knows".to_owned()
        } else {
            names.join(", ")
        }
    }
}

impl Capabilities {
    /// Reads the lines of a `250` reply to `EHLO`: the first is the
    /// server's greeting, the rest one extension each.
    pub(crate) fn parse(reply: &Reply) -> Self {
        let mut capabilities = Self::default();
        for line in reply.lines.iter().skip(1) {
            let mut words = line.split_ascii_whitespace();
            let Some(keyword) = words.next() else {
                continue;
            };
            if keyword.eq_ignore_ascii_case("STARTTLS") {
                capabilities.starttls = true;
            } else if keyword.eq_ignore_ascii_case("PIPELINING") {
                capabilities.pipelining = true;
            } else if keyword.eq_ignore_ascii_case("8BITMIME") {
                capabilities.eight_bit_mime = true;
            } else if keyword.eq_ignore_ascii_case("SMTPUTF8") {
                capabilities.smtp_utf8 = true;
            } else if keyword.eq_ignore_ascii_case("DSN") {
                capabilities.dsn = true;
            } else if keyword.eq_ignore_ascii_case("CHUNKING") {
                capabilities.chunking = true;
            } else if keyword.eq_ignore_ascii_case("SIZE") {
                // A missing or unreadable limit counts as none stated.
                capabilities.size = Some(words.next().and_then(|n| n.parse().ok()).unwrap_or(0));
            } else if keyword.eq_ignore_ascii_case("AUTH") {
                capabilities.auth.advertised = true;
                words.for_each(|name| capabilities.auth.add(name));
            } else if keyword
                .get(..5)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("AUTH="))
            {
                // The form of servers from before RFC 2554: `AUTH=LOGIN PLAIN`.
                capabilities.auth.advertised = true;
                keyword
                    .get(5..)
                    .into_iter()
                    .chain(words)
                    .for_each(|name| capabilities.auth.add(name));
            }
        }
        capabilities
    }

    /// What the engine may rely on.
    pub(crate) fn features(&self) -> SubmissionFeatures {
        SubmissionFeatures {
            max_size: self.size.filter(|&limit| limit > 0),
            eight_bit_mime: self.eight_bit_mime,
            smtp_utf8: self.smtp_utf8,
            dsn: self.dsn,
            chunking: self.chunking,
            pipelining: self.pipelining,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ehlo(lines: &[&str]) -> Capabilities {
        Capabilities::parse(&Reply {
            code: 250,
            lines: lines.iter().map(|line| (*line).to_owned()).collect(),
        })
    }

    #[test]
    fn extensions_are_read_whatever_their_case() {
        let capabilities = ehlo(&[
            "mx.example.org greets you",
            "pipelining",
            "8BITMIME",
            "SmtpUtf8",
            "DSN",
            "CHUNKING",
            "STARTTLS",
            "SIZE 35882577",
            "ENHANCEDSTATUSCODES",
        ]);
        assert!(capabilities.pipelining);
        assert!(capabilities.eight_bit_mime);
        assert!(capabilities.smtp_utf8);
        assert!(capabilities.dsn);
        assert!(capabilities.chunking);
        assert!(capabilities.starttls);
        assert_eq!(capabilities.size, Some(35_882_577));
        assert!(!capabilities.auth.advertised);
        assert_eq!(
            capabilities.features(),
            SubmissionFeatures {
                max_size: Some(35_882_577),
                eight_bit_mime: true,
                smtp_utf8: true,
                dsn: true,
                chunking: true,
                pipelining: true,
            }
        );
    }

    #[test]
    fn the_first_line_is_a_greeting_not_an_extension() {
        let capabilities = ehlo(&["PIPELINING", "STARTTLS"]);
        assert!(!capabilities.pipelining);
        assert!(capabilities.starttls);
    }

    #[test]
    fn size_without_a_limit_states_none() {
        for line in ["SIZE", "SIZE 0", "SIZE many"] {
            let capabilities = ehlo(&["mx", line]);
            assert_eq!(capabilities.size, Some(0), "{line}");
            assert_eq!(capabilities.features().max_size, None, "{line}");
        }
        assert_eq!(ehlo(&["mx"]).size, None);
    }

    #[test]
    fn auth_lists_known_mechanisms_and_notes_unknown_ones() {
        let capabilities = ehlo(&["mx", "AUTH CRAM-MD5 plain XOAUTH2 GSSAPI"]);
        assert!(capabilities.auth.advertised);
        assert!(capabilities.auth.plain);
        assert!(capabilities.auth.xoauth2);
        assert!(!capabilities.auth.login);
        assert!(!capabilities.auth.oauthbearer);
        assert_eq!(capabilities.auth.names(), "PLAIN, XOAUTH2");

        let only_unknown = ehlo(&["mx", "AUTH GSSAPI"]);
        assert!(only_unknown.auth.advertised);
        assert_eq!(only_unknown.auth.names(), "none it knows");
    }

    #[test]
    fn the_old_auth_equals_form_is_read_too() {
        let capabilities = ehlo(&["mx", "AUTH=LOGIN PLAIN", "AUTH OAUTHBEARER"]);
        assert!(capabilities.auth.login);
        assert!(capabilities.auth.plain);
        assert!(capabilities.auth.oauthbearer);
    }
}
