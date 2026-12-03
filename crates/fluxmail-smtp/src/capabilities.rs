//! What a server's `EHLO` reply says it can do (RFC 5321 section 4.1.1.1).

use fluxmail_engine::{FutureRelease, SubmissionFeatures};

use crate::reply::Reply;
use crate::stamp;

/// The extensions of one server, as far as the session uses them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Capabilities {
    pub(crate) starttls: bool,
    pub(crate) pipelining: bool,
    pub(crate) eight_bit_mime: bool,
    pub(crate) smtp_utf8: bool,
    pub(crate) dsn: bool,
    pub(crate) chunking: bool,
    /// `REQUIRETLS` (RFC 8689). A server offers it over TLS only.
    pub(crate) require_tls: bool,
    /// `FUTURERELEASE` (RFC 4865). A server that lists it without the
    /// interval and date it holds messages for counts as not offering it:
    /// no limit could be kept.
    pub(crate) future_release: Option<FutureRelease>,
    /// `Some(0)`: `SIZE` is offered with no limit stated.
    pub(crate) size: Option<u64>,
    pub(crate) auth: AuthMechanisms,
    /// `BINARYMIME` (RFC 3030). Only usable with CHUNKING: see [`Self::binary`].
    binary_mime: bool,
    /// `MT-PRIORITY` (RFC 6710) with the priority assignment policy it
    /// names; a policy not known counts as no offer, since no value of it
    /// could be chosen.
    pub(crate) mt_priority: Option<PriorityPolicy>,
    /// `DELIVERBY` (RFC 2852): the shortest deadline the server accepts, in
    /// seconds (`Some(0)`: no minimum stated).
    pub(crate) deliver_by: Option<u32>,
    /// `ENHANCEDSTATUSCODES` (RFC 2034): replies lead with a status code
    /// that says more than the reply code does.
    pub(crate) enhanced_status_codes: bool,
    /// `BURL imap` (RFC 4468): the server takes a message from an IMAP URL
    /// in place of its text. A `BURL` line that names no `imap` scheme
    /// counts as no offer.
    pub(crate) burl_imap: bool,
    pub(crate) limits: Limits,
}

/// The priority assignment policy a server names after `MT-PRIORITY`
/// (RFC 6710 section 3): what its numbers stand for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriorityPolicy {
    /// Appendix B: the default when the server names none.
    Mixer,
    /// Appendix A: military messaging.
    Stanag4406,
    /// Appendix C: national security and emergency preparedness.
    Nsep,
}

/// `LIMITS` (RFC 9422): what the server takes in one transaction or session.
/// A limit not stated, or not a positive number, is `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Limits {
    /// `RCPTMAX`: recipients in one transaction.
    pub(crate) rcpt_max: Option<u32>,
    /// `MAILMAX`: transactions in one session.
    pub(crate) mail_max: Option<u32>,
    /// `RCPTDOMAINMAX`: distinct recipient domains in one transaction.
    pub(crate) rcpt_domain_max: Option<u32>,
}

impl Limits {
    /// Reads the parameters of a `LIMITS` line; the ones not known are skipped.
    fn parse<'a>(parameters: impl Iterator<Item = &'a str>) -> Self {
        let mut limits = Self::default();
        for parameter in parameters {
            let Some((name, value)) = parameter.split_once('=') else {
                continue;
            };
            let value = value.parse::<u32>().ok().filter(|&n| n > 0);
            if name.eq_ignore_ascii_case("RCPTMAX") {
                limits.rcpt_max = value;
            } else if name.eq_ignore_ascii_case("MAILMAX") {
                limits.mail_max = value;
            } else if name.eq_ignore_ascii_case("RCPTDOMAINMAX") {
                limits.rcpt_domain_max = value;
            }
        }
        limits
    }
}

/// The SASL mechanisms the server lists in `AUTH`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AuthMechanisms {
    /// The server lists `AUTH`, with mechanisms the session knows or not.
    pub(crate) advertised: bool,
    /// Uppercase, in the order listed.
    names: Vec<String>,
}

impl AuthMechanisms {
    fn add(&mut self, name: &str) {
        self.names.push(name.to_ascii_uppercase());
    }

    /// Whether the server offers the mechanism `name`.
    pub(crate) fn offers(&self, name: &str) -> bool {
        self.names.iter().any(|offered| offered == name)
    }

    /// The offered mechanisms, for an error message.
    pub(crate) fn names(&self) -> String {
        if self.names.is_empty() {
            "none".to_owned()
        } else {
            self.names.join(", ")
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
            } else if keyword.eq_ignore_ascii_case("REQUIRETLS") {
                capabilities.require_tls = true;
            } else if keyword.eq_ignore_ascii_case("BINARYMIME") {
                capabilities.binary_mime = true;
            } else if keyword.eq_ignore_ascii_case("MT-PRIORITY") {
                capabilities.mt_priority = match words.next() {
                    None => Some(PriorityPolicy::Mixer),
                    Some(name) if name.eq_ignore_ascii_case("MIXER") => Some(PriorityPolicy::Mixer),
                    Some(name) if name.eq_ignore_ascii_case("STANAG4406") => {
                        Some(PriorityPolicy::Stanag4406)
                    }
                    Some(name) if name.eq_ignore_ascii_case("NSEP") => Some(PriorityPolicy::Nsep),
                    Some(_) => None,
                };
            } else if keyword.eq_ignore_ascii_case("DELIVERBY") {
                // A missing or unreadable minimum counts as none stated.
                capabilities.deliver_by =
                    Some(words.next().and_then(|n| n.parse().ok()).unwrap_or(0));
            } else if keyword.eq_ignore_ascii_case("ENHANCEDSTATUSCODES") {
                capabilities.enhanced_status_codes = true;
            } else if keyword.eq_ignore_ascii_case("BURL") {
                capabilities.burl_imap = words.any(|scheme| scheme.eq_ignore_ascii_case("imap"));
            } else if keyword.eq_ignore_ascii_case("LIMITS") {
                capabilities.limits = Limits::parse(words);
            } else if keyword.eq_ignore_ascii_case("FUTURERELEASE") {
                capabilities.future_release = words
                    .next()
                    .and_then(|interval| interval.parse().ok())
                    .zip(words.next().and_then(stamp::parse))
                    .map(|(max_interval, max_until)| FutureRelease {
                        max_interval,
                        max_until,
                    });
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
            require_tls: self.require_tls,
            pipelining: self.pipelining,
            future_release: self.future_release,
            binary_mime: self.binary(),
            priority: self.mt_priority.is_some(),
            deliver_by: self.deliver_by,
            enhanced_status_codes: self.enhanced_status_codes,
            max_recipients: self.limits.rcpt_max,
            max_transactions: self.limits.mail_max,
            burl_imap: self.burl_imap,
            max_recipient_domains: self.limits.rcpt_domain_max,
        }
    }

    /// Whether a message may hold any bytes: `BINARYMIME` is only usable
    /// with the `BDAT` command of `CHUNKING` (RFC 3030 section 3).
    pub(crate) fn binary(&self) -> bool {
        self.binary_mime && self.chunking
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
            "requiretls",
            "STARTTLS",
            "SIZE 35882577",
            "ENHANCEDSTATUSCODES",
        ]);
        assert!(capabilities.pipelining);
        assert!(capabilities.eight_bit_mime);
        assert!(capabilities.smtp_utf8);
        assert!(capabilities.dsn);
        assert!(capabilities.chunking);
        assert!(capabilities.require_tls);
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
                require_tls: true,
                pipelining: true,
                enhanced_status_codes: true,
                ..SubmissionFeatures::default()
            }
        );
    }

    #[test]
    fn future_release_names_how_far_ahead_the_server_holds_a_message() {
        let capabilities = ehlo(&["mx", "FUTURERELEASE 86400 2030-01-02T03:04:05Z"]);
        assert_eq!(
            capabilities.features().future_release,
            Some(FutureRelease {
                max_interval: 86_400,
                max_until: 1_893_553_445,
            })
        );
        for line in [
            "FUTURERELEASE",
            "FUTURERELEASE 86400",
            "FUTURERELEASE soon 2030-01-02T03:04:05Z",
            "FUTURERELEASE 86400 2030-01-02",
        ] {
            assert_eq!(ehlo(&["mx", line]).future_release, None, "{line}");
        }
        assert_eq!(ehlo(&["mx"]).future_release, None);
    }

    #[test]
    fn binarymime_counts_only_with_chunking() {
        let both = ehlo(&["mx", "BINARYMIME", "CHUNKING"]);
        assert!(both.binary());
        assert!(both.features().binary_mime);
        let alone = ehlo(&["mx", "BINARYMIME"]);
        assert!(!alone.binary());
        assert!(!alone.features().binary_mime);
    }

    #[test]
    fn burl_counts_only_when_it_names_the_imap_scheme() {
        assert!(ehlo(&["mx", "BURL imap"]).features().burl_imap);
        assert!(ehlo(&["mx", "burl imaps IMAP"]).burl_imap);
        for line in ["BURL", "BURL imaps"] {
            assert!(!ehlo(&["mx", line]).burl_imap, "{line}");
        }
        assert!(!ehlo(&["mx"]).burl_imap);
    }

    #[test]
    fn mt_priority_names_its_policy() {
        for (line, policy) in [
            ("MT-PRIORITY", Some(PriorityPolicy::Mixer)),
            ("MT-PRIORITY MIXER", Some(PriorityPolicy::Mixer)),
            ("mt-priority stanag4406", Some(PriorityPolicy::Stanag4406)),
            ("MT-PRIORITY NSEP", Some(PriorityPolicy::Nsep)),
            ("MT-PRIORITY SOMETHING-NEW", None),
        ] {
            let capabilities = ehlo(&["mx", line]);
            assert_eq!(capabilities.mt_priority, policy, "{line}");
            assert_eq!(capabilities.features().priority, policy.is_some(), "{line}");
        }
        assert_eq!(ehlo(&["mx"]).mt_priority, None);
    }

    #[test]
    fn deliverby_names_the_shortest_deadline() {
        assert_eq!(
            ehlo(&["mx", "DELIVERBY 300"]).features().deliver_by,
            Some(300)
        );
        for line in ["DELIVERBY", "DELIVERBY soon"] {
            assert_eq!(ehlo(&["mx", line]).features().deliver_by, Some(0), "{line}");
        }
        assert_eq!(ehlo(&["mx"]).features().deliver_by, None);
    }

    #[test]
    fn enhanced_status_codes_are_noted_only_when_offered() {
        assert!(
            ehlo(&["mx", "ENHANCEDSTATUSCODES"])
                .features()
                .enhanced_status_codes
        );
        assert!(!ehlo(&["mx", "PIPELINING"]).features().enhanced_status_codes);
    }

    #[test]
    fn limits_are_read_by_name_and_what_is_not_a_limit_is_skipped() {
        let features = ehlo(&[
            "mx",
            "LIMITS RCPTMAX=100 mailmax=5 RCPTDOMAINMAX=3 NEWTHING=9",
        ])
        .features();
        assert_eq!(features.max_recipients, Some(100));
        assert_eq!(features.max_transactions, Some(5));
        assert_eq!(features.max_recipient_domains, Some(3));

        let features = ehlo(&["mx", "LIMITS RCPTMAX=0 MAILMAX=many RCPTDOMAINMAX"]).features();
        assert_eq!(features.max_recipients, None);
        assert_eq!(features.max_transactions, None);
        assert_eq!(features.max_recipient_domains, None);

        let features = ehlo(&["mx", "LIMITS"]).features();
        assert_eq!(features.max_recipients, None);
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
        assert!(capabilities.auth.offers("PLAIN"));
        assert!(capabilities.auth.offers("XOAUTH2"));
        assert!(capabilities.auth.offers("CRAM-MD5"));
        assert!(!capabilities.auth.offers("LOGIN"));
        assert_eq!(
            capabilities.auth.names(),
            "CRAM-MD5, PLAIN, XOAUTH2, GSSAPI"
        );

        let none = ehlo(&["mx", "PIPELINING"]);
        assert!(!none.auth.advertised);
        assert_eq!(none.auth.names(), "none");
    }

    #[test]
    fn the_old_auth_equals_form_is_read_too() {
        let capabilities = ehlo(&["mx", "AUTH=LOGIN PLAIN", "AUTH OAUTHBEARER"]);
        assert!(capabilities.auth.offers("LOGIN"));
        assert!(capabilities.auth.offers("PLAIN"));
        assert!(capabilities.auth.offers("OAUTHBEARER"));
    }
}
