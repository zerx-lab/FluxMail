//! Mail server discovery: what an address's IMAP and SMTP servers are.
//!
//! [`Autoconfig`] asks, in order, until one answers with settings:
//!
//! 1. the built-in providers (offline),
//! 2. `https://autoconfig.<domain>/mail/config-v1.1.xml?emailaddress=<address>`,
//! 3. `https://<domain>/.well-known/autoconfig/mail/config-v1.1.xml`,
//! 4. Thunderbird's database, `https://autoconfig.thunderbird.net/v1.1/<domain>`.
//!
//! Only encrypted servers are returned, and only ones a password can log in
//! to. MX lookups are not made.

mod fetch;
mod parse;
mod presets;
mod template;

use std::time::Duration;

use fluxmail_engine::{Discovery, DiscoveryError};
use fluxmail_proto::{EmailAddress, ServerSettings};

use crate::fetch::{Fetch, Https, Unreachable};
use crate::template::Identity;

/// Finds server settings from built-in providers and published autoconfig
/// documents.
pub struct Autoconfig {
    fetcher: Box<dyn Fetch>,
}

impl Autoconfig {
    /// How long one HTTP request may take, redirects included.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

    pub fn new() -> Self {
        Self::with_timeout(Self::DEFAULT_TIMEOUT)
    }

    /// Like [`Autoconfig::new`] with `timeout` as the limit for each HTTP
    /// request. A lookup makes up to three, one after another.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self::with_fetcher(Box::new(Https::new(timeout)))
    }

    fn with_fetcher(fetcher: Box<dyn Fetch>) -> Self {
        Self { fetcher }
    }
}

impl Default for Autoconfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Every network source failed before any of them could answer.
#[derive(Debug, thiserror::Error)]
#[error("no autoconfig server could be reached; last failure: {0}")]
struct NoSourceReachable(Unreachable);

impl Discovery for Autoconfig {
    fn discover(&self, address: &EmailAddress) -> Result<Option<ServerSettings>, DiscoveryError> {
        let Some(identity) = Identity::new(address) else {
            return Ok(None);
        };
        if let Some(settings) = presets::lookup(&identity) {
            return Ok(Some(settings));
        }

        let mut answered = false;
        let mut last_failure = None;
        for url in document_urls(&identity) {
            match self.fetcher.get(&url) {
                Ok(Some(document)) => {
                    answered = true;
                    if let Some(settings) = parse::parse(&document, &identity) {
                        return Ok(Some(settings));
                    }
                }
                Ok(None) => answered = true,
                Err(failure) => last_failure = Some(failure),
            }
        }
        match last_failure {
            Some(failure) if !answered => Err(DiscoveryError::new(NoSourceReachable(failure))),
            _ => Ok(None),
        }
    }
}

/// The network sources for `identity`, best first. Empty for an
/// internationalised domain: its ASCII form is not computed here, so only
/// the built-in providers can answer for it.
fn document_urls(identity: &Identity<'_>) -> Vec<String> {
    let domain = identity.domain();
    if !domain.is_ascii() {
        return Vec::new();
    }
    vec![
        format!(
            "https://autoconfig.{domain}/mail/config-v1.1.xml?emailaddress={}",
            percent_encode(identity.address())
        ),
        format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
        format!("https://autoconfig.thunderbird.net/v1.1/{domain}"),
    ]
}

/// Escapes everything but RFC 3986 unreserved characters.
fn percent_encode(text: &str) -> String {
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use fluxmail_proto::Security;

    use super::*;

    /// What a scripted URL does when fetched.
    #[derive(Clone)]
    enum Reply {
        Document(String),
        Nothing,
        Unreachable,
    }

    /// Answers from a script and records every URL asked, in order.
    #[derive(Clone, Default)]
    struct Script {
        replies: Arc<Mutex<HashMap<String, Reply>>>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Script {
        fn reply(self, url: &str, reply: Reply) -> Self {
            self.replies.lock().unwrap().insert(url.to_owned(), reply);
            self
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }

        fn discovery(&self) -> Autoconfig {
            Autoconfig::with_fetcher(Box::new(self.clone()))
        }
    }

    impl Fetch for Script {
        fn get(&self, url: &str) -> Result<Option<String>, Unreachable> {
            self.asked.lock().unwrap().push(url.to_owned());
            let reply = self.replies.lock().unwrap().get(url).cloned();
            match reply.unwrap_or(Reply::Unreachable) {
                Reply::Document(document) => Ok(Some(document)),
                Reply::Nothing => Ok(None),
                Reply::Unreachable => Err(Unreachable {
                    url: url.to_owned(),
                    reason: "connection refused".to_owned(),
                }),
            }
        }
    }

    const OWN: &str =
        "https://autoconfig.example.org/mail/config-v1.1.xml?emailaddress=ann%40example.org";
    const WELL_KNOWN: &str = "https://example.org/.well-known/autoconfig/mail/config-v1.1.xml";
    const ISPDB: &str = "https://autoconfig.thunderbird.net/v1.1/example.org";

    fn config(host: &str) -> String {
        format!(
            r#"<clientConfig><emailProvider id="example.org">
              <incomingServer type="imap"><hostname>imap.{host}</hostname><port>993</port>
                <socketType>SSL</socketType><username>%EMAILADDRESS%</username></incomingServer>
              <outgoingServer type="smtp"><hostname>smtp.{host}</hostname><port>587</port>
                <socketType>STARTTLS</socketType><username>%EMAILADDRESS%</username></outgoingServer>
            </emailProvider></clientConfig>"#
        )
    }

    fn address(text: &str) -> EmailAddress {
        EmailAddress::parse(text).unwrap()
    }

    #[test]
    fn every_preset_domain_resolves_without_a_request() {
        let script = Script::default();
        let discovery = script.discovery();
        let domains: Vec<_> = presets::domains().collect();
        assert!(domains.len() >= 20);
        for domain in domains {
            let settings = discovery
                .discover(&address(&format!("someone@{domain}")))
                .unwrap()
                .unwrap_or_else(|| panic!("no preset for {domain}"));
            assert_eq!(settings.incoming.security, Security::Tls, "{domain}");
            assert_eq!(settings.incoming.port, 993, "{domain}");
            assert!(settings.incoming.host.starts_with("imap."), "{domain}");
            assert!(!settings.username.is_empty(), "{domain}");
        }
        assert!(script.asked().is_empty());
    }

    #[test]
    fn presets_follow_the_provider_documentation() {
        let discovery = Script::default().discovery();
        let icloud = discovery
            .discover(&address("Ann@iCloud.com"))
            .unwrap()
            .unwrap();
        assert_eq!(icloud.incoming.host, "imap.mail.me.com");
        assert_eq!(icloud.outgoing.host, "smtp.mail.me.com");
        assert_eq!(icloud.outgoing.port, 587);
        assert_eq!(icloud.outgoing.security, Security::StartTls);
        assert_eq!(icloud.username, "Ann");

        let gmail = discovery
            .discover(&address("ann@googlemail.com"))
            .unwrap()
            .unwrap();
        assert_eq!(gmail.incoming.host, "imap.gmail.com");
        assert_eq!(gmail.outgoing.port, 465);
        assert_eq!(gmail.username, "ann@googlemail.com");

        let foxmail = discovery
            .discover(&address("ann@foxmail.com"))
            .unwrap()
            .unwrap();
        assert_eq!(foxmail.incoming.host, "imap.qq.com");
    }

    #[test]
    fn microsoft_domains_are_not_preset() {
        let script = Script::default().reply(
            "https://autoconfig.thunderbird.net/v1.1/outlook.com",
            Reply::Nothing,
        );
        let found = script
            .discovery()
            .discover(&address("ann@outlook.com"))
            .unwrap();
        assert_eq!(found, None);
        assert!(!script.asked().is_empty());
    }

    #[test]
    fn sources_are_asked_in_order_until_one_has_settings() {
        let script = Script::default()
            .reply(OWN, Reply::Nothing)
            .reply(WELL_KNOWN, Reply::Document(config("wellknown.example.org")))
            .reply(ISPDB, Reply::Document(config("ispdb.example.org")));
        let settings = script
            .discovery()
            .discover(&address("ann@example.org"))
            .unwrap()
            .unwrap();
        assert_eq!(settings.incoming.host, "imap.wellknown.example.org");
        assert_eq!(settings.outgoing.security, Security::StartTls);
        assert_eq!(script.asked(), [OWN, WELL_KNOWN]);
    }

    #[test]
    fn the_domains_own_server_wins() {
        let script = Script::default().reply(OWN, Reply::Document(config("own.example.org")));
        let settings = script
            .discovery()
            .discover(&address("ann@example.org"))
            .unwrap()
            .unwrap();
        assert_eq!(settings.incoming.host, "imap.own.example.org");
        assert_eq!(script.asked(), [OWN]);
    }

    #[test]
    fn unusable_documents_fall_through_to_the_next_source() {
        let script = Script::default()
            .reply(OWN, Reply::Document("<html>soft 404</html>".into()))
            .reply(WELL_KNOWN, Reply::Unreachable)
            .reply(ISPDB, Reply::Document(config("ispdb.example.org")));
        let settings = script
            .discovery()
            .discover(&address("ann@example.org"))
            .unwrap()
            .unwrap();
        assert_eq!(settings.incoming.host, "imap.ispdb.example.org");
        assert_eq!(script.asked(), [OWN, WELL_KNOWN, ISPDB]);
    }

    #[test]
    fn nothing_anywhere_is_none_not_an_error() {
        let script = Script::default()
            .reply(OWN, Reply::Nothing)
            .reply(WELL_KNOWN, Reply::Nothing)
            .reply(ISPDB, Reply::Nothing);
        assert_eq!(
            script
                .discovery()
                .discover(&address("ann@example.org"))
                .unwrap(),
            None
        );
        assert_eq!(script.asked(), [OWN, WELL_KNOWN, ISPDB]);
    }

    #[test]
    fn a_domain_without_its_own_servers_still_answers_none() {
        // The usual case for a small domain: its hosts do not resolve, but
        // Thunderbird's database answers 404.
        let script = Script::default().reply(ISPDB, Reply::Nothing);
        assert_eq!(
            script
                .discovery()
                .discover(&address("ann@example.org"))
                .unwrap(),
            None
        );
    }

    #[test]
    fn all_sources_unreachable_is_an_error() {
        let script = Script::default();
        let error = script
            .discovery()
            .discover(&address("ann@example.org"))
            .unwrap_err();
        assert!(error.to_string().contains("connection refused"), "{error}");
        assert_eq!(script.asked(), [OWN, WELL_KNOWN, ISPDB]);
    }

    #[test]
    fn internationalised_domains_make_no_requests() {
        let script = Script::default();
        let found = script
            .discovery()
            .discover(&address("ann@bücher.example"))
            .unwrap();
        assert_eq!(found, None);
        assert!(script.asked().is_empty());
    }

    #[test]
    fn the_address_is_escaped_in_the_query() {
        let script = Script::default();
        drop(script.discovery().discover(&address("a+b@example.org")));
        assert_eq!(
            script.asked().first().map(String::as_str),
            Some(
                "https://autoconfig.example.org/mail/config-v1.1.xml?emailaddress=a%2Bb%40example.org"
            )
        );
    }
}
