//! Mail server discovery: what an address's servers are and how to sign in
//! to them, over IMAP, POP3, JMAP or the Gmail API.
//!
//! [`Autoconfig`] asks, in order, until one source answers with settings:
//!
//! 1. the built-in providers (offline): Gmail over its API; Outlook.com,
//!    Yahoo and AOL with OAuth 2.0; Fastmail over JMAP; iCloud and the
//!    Chinese providers with a password;
//! 2. `https://autoconfig.<domain>/mail/config-v1.1.xml?emailaddress=<address>`;
//! 3. `https://<domain>/.well-known/autoconfig/mail/config-v1.1.xml`;
//! 4. Thunderbird's database, `https://autoconfig.thunderbird.net/v1.1/<domain>`;
//! 5. JMAP (RFC 8620 §2.2): `https://<domain>/.well-known/jmap`, then the
//!    host of the `_jmap._tcp.<domain>` SRV record;
//! 6. DNS SRV records (RFC 6186, preferring implicit TLS as RFC 8314
//!    asks): `_imaps`, `_imap`, `_pop3s`, `_pop3` and `_submissions`,
//!    `_submission`;
//! 7. the domain's mail exchanger: a known hosting provider (Google
//!    Workspace, Microsoft 365, Yahoo, Fastmail) by name, else Thunderbird's
//!    database for the exchanger's registrable domain;
//! 8. Microsoft Autodiscover v2, which tells whether the domain is on
//!    Microsoft 365.
//!
//! IMAP is preferred over POP3: a POP3 account is returned only when no
//! source has anything better, so it comes last whichever source found it.
//! Only encrypted servers are returned. A password account is offered
//! where the servers take one; OAuth 2.0 where the provider is known and
//! the servers offer it.
//!
//! # Privacy
//!
//! Steps 5 to 7 ask DNS, which has no portable synchronous API: no resolver
//! crate fits every platform FluxMail ships on without an async runtime.
//! Questions go to a DNS-over-HTTPS resolver instead
//! ([`Autoconfig::DEFAULT_RESOLVER`], Cloudflare, replaceable with
//! [`Autoconfig::with_resolver`]). It sees the domain of the address (not
//! the part before the `@`) and is trusted for the answers; SRV answers
//! naming a host outside the address's own domain are refused unless the
//! resolver validated them with DNSSEC. [`Autoconfig::without_dns`] drops
//! these steps.
//!
//! The other sources see the domain too (the domain's own servers, and
//! Thunderbird's database), and the first of them also the whole address.
//! Step 8 sends the whole address to Microsoft, which is why it is last.
//!
//! Every host and port from the network is validated: fully qualified
//! names or public IPv4 addresses only, ports 1 to 65535, session URLs
//! plain HTTPS.

mod dns;
mod fetch;
mod jmap;
mod microsoft;
mod parse;
mod presets;
mod srv;
mod tally;
mod template;
#[cfg(test)]
mod testing;
mod valid;

use std::time::Duration;

use fluxmail_engine::{Discovery, DiscoveryError};
use fluxmail_proto::{Auth, EmailAddress, OAuthProvider, ServerSettings};

pub use crate::dns::InvalidResolver;
use crate::dns::Resolver;
use crate::fetch::{Fetch, Https, Unreachable};
use crate::tally::Tally;
use crate::template::{Identity, percent_encode};

/// How many registrable domains of a domain's mail exchangers are looked up
/// in Thunderbird's database.
const MX_SITES: usize = 3;

/// Finds server settings from built-in providers, published autoconfig
/// documents, DNS and the providers' own discovery services.
pub struct Autoconfig {
    fetcher: Box<dyn Fetch>,
    /// The DNS-over-HTTPS resolver; `None` turns the DNS sources off.
    resolver: Option<String>,
}

impl Autoconfig {
    /// How long one HTTP request may take, redirects included.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

    /// The DNS-over-HTTPS JSON resolver asked for SRV and MX records.
    pub const DEFAULT_RESOLVER: &'static str = "https://cloudflare-dns.com/dns-query";

    pub fn new() -> Self {
        Self::with_timeout(Self::DEFAULT_TIMEOUT)
    }

    /// Like [`Autoconfig::new`] with `timeout` as the limit for each HTTP
    /// request. A lookup makes its requests one after another, up to a
    /// dozen when no early source answers.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self::with_fetcher(Box::new(Https::new(timeout)))
    }

    /// Asks the DNS-over-HTTPS resolver at `url` (the JSON API Cloudflare
    /// and Google serve, `application/dns-json`) for SRV and MX records.
    /// `url` must be `https://host[:port]/path` without a query.
    pub fn with_resolver(mut self, url: &str) -> Result<Self, InvalidResolver> {
        dns::check(url)?;
        self.resolver = Some(url.to_owned());
        Ok(self)
    }

    /// Skips every source that needs DNS: SRV records (RFC 6186, JMAP) and
    /// the mail exchanger lookup. The domain's own servers, Thunderbird's
    /// database and the providers' services are still asked.
    #[must_use]
    pub fn without_dns(mut self) -> Self {
        self.resolver = None;
        self
    }

    fn with_fetcher(fetcher: Box<dyn Fetch>) -> Self {
        Self {
            fetcher,
            resolver: Some(Self::DEFAULT_RESOLVER.to_owned()),
        }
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
        // An internationalised domain would need its ASCII form first, which
        // is not computed here: only the built-in providers answer for it.
        let domain = identity.domain();
        if !domain.is_ascii() || !valid::is_host(domain) {
            return Ok(None);
        }

        let fetch = &*self.fetcher;
        let resolver = self
            .resolver
            .as_deref()
            .map(|base| Resolver::new(fetch, base));
        let mut search = Search {
            fetch,
            resolver: resolver.as_ref(),
            identity: &identity,
            tally: Tally::default(),
            pop3: None,
        };
        match search.run() {
            Some(settings) => Ok(Some(settings)),
            None => match search.tally.into_failure() {
                Some(failure) => Err(DiscoveryError::new(NoSourceReachable(failure))),
                None => Ok(None),
            },
        }
    }
}

/// One discovery run: the sources in order, with what they learned.
struct Search<'a> {
    fetch: &'a dyn Fetch,
    resolver: Option<&'a Resolver<'a>>,
    identity: &'a Identity<'a>,
    tally: Tally,
    /// The first POP3 account a source offered, kept in case nothing better
    /// turns up.
    pop3: Option<ServerSettings>,
}

impl Search<'_> {
    fn run(&mut self) -> Option<ServerSettings> {
        let stages: [fn(&mut Self) -> Option<ServerSettings>; 5] = [
            Self::documents,
            Self::jmap,
            Self::srv,
            Self::mx,
            Self::microsoft,
        ];
        for stage in stages {
            let found = stage(self);
            if let Some(settings) = self.settle(found) {
                return Some(settings);
            }
        }
        self.pop3.take()
    }

    /// Prefers the Gmail API for a Google OAuth account signing in as this
    /// address, and shelves POP3 so a later source can still offer better.
    fn settle(&mut self, found: Option<ServerSettings>) -> Option<ServerSettings> {
        match found {
            Some(settings @ (ServerSettings::Imap(_) | ServerSettings::Pop3(_)))
                if settings.auth() == Auth::OAuth2(OAuthProvider::Google)
                    && settings
                        .username()
                        .is_some_and(|name| name.eq_ignore_ascii_case(self.identity.address())) =>
            {
                Some(ServerSettings::Gmail)
            }
            Some(pop3 @ ServerSettings::Pop3(_)) => {
                self.pop3.get_or_insert(pop3);
                None
            }
            other => other,
        }
    }

    /// The domain's own autoconfig documents, then Thunderbird's database.
    fn documents(&mut self) -> Option<ServerSettings> {
        for url in document_urls(self.identity) {
            let found = self.document(&url);
            if let Some(settings) = self.settle(found) {
                return Some(settings);
            }
        }
        None
    }

    /// The settings in the autoconfig document at `url`.
    fn document(&mut self, url: &str) -> Option<ServerSettings> {
        let document = self.tally.note(fetch::document(self.fetch, url))?;
        parse::parse(&document, self.identity)
    }

    fn jmap(&mut self) -> Option<ServerSettings> {
        jmap::discover(self.fetch, self.resolver, self.identity, &mut self.tally)
    }

    fn srv(&mut self) -> Option<ServerSettings> {
        srv::discover(self.resolver?, self.identity, &mut self.tally)
    }

    /// The domain's most preferred mail exchangers say who hosts its mail:
    /// a hosting provider with built-in settings, else the settings
    /// Thunderbird's database holds for the exchanger's own domain.
    fn mx(&mut self) -> Option<ServerSettings> {
        let identity = self.identity;
        let domain = identity.domain();
        let answer = self.tally.note(self.resolver?.mx(domain))?;
        let best = answer
            .records
            .iter()
            .map(|record| record.preference)
            .min()?;
        let hosts: Vec<&str> = answer
            .records
            .iter()
            .filter(|record| record.preference == best)
            .map(|record| record.host.as_str())
            .collect();
        if let Some(settings) = hosts
            .iter()
            .find_map(|host| presets::hosted(host, identity))
        {
            return Some(settings);
        }
        let mut tried: Vec<&str> = Vec::new();
        for host in hosts {
            let Some(site) = valid::registrable(host) else {
                continue;
            };
            if site == domain || tried.contains(&site) {
                continue;
            }
            if tried.len() == MX_SITES {
                break;
            }
            tried.push(site);
            let found = self.document(&ispdb_url(site));
            if let Some(settings) = self.settle(found) {
                return Some(settings);
            }
        }
        None
    }

    fn microsoft(&mut self) -> Option<ServerSettings> {
        microsoft::discover(self.fetch, self.identity, &mut self.tally)
    }
}

fn ispdb_url(domain: &str) -> String {
    format!("https://autoconfig.thunderbird.net/v1.1/{domain}")
}

/// The domain's own autoconfig documents, then Thunderbird's database.
fn document_urls(identity: &Identity<'_>) -> [String; 3] {
    let domain = identity.domain();
    [
        format!(
            "https://autoconfig.{domain}/mail/config-v1.1.xml?emailaddress={}",
            percent_encode(identity.address())
        ),
        format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
        ispdb_url(domain),
    ]
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{ImapSettings, Security};

    use super::*;
    use crate::testing::{RESOLVER, Reply, Script, doh};

    const OWN: &str =
        "https://autoconfig.example.org/mail/config-v1.1.xml?emailaddress=ann%40example.org";
    const WELL_KNOWN: &str = "https://example.org/.well-known/autoconfig/mail/config-v1.1.xml";
    const ISPDB: &str = "https://autoconfig.thunderbird.net/v1.1/example.org";
    const JMAP: &str = "https://example.org/.well-known/jmap";
    const AUTODISCOVER: &str = "https://autodiscover-s.outlook.com/autodiscover/autodiscover.json/v1.0/ann%40example.org?Protocol=AutodiscoverV1";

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

    fn pop3_config(host: &str) -> String {
        config(host)
            .replace("type=\"imap\"", "type=\"pop3\"")
            .replace("imap.", "pop.")
            .replace("993", "995")
    }

    fn address(text: &str) -> EmailAddress {
        EmailAddress::parse(text).unwrap()
    }

    fn discovery(script: &Script) -> Autoconfig {
        Autoconfig::with_fetcher(Box::new(script.clone()))
            .with_resolver(RESOLVER)
            .unwrap()
    }

    fn discover(script: &Script) -> Option<ServerSettings> {
        discovery(script)
            .discover(&address("ann@example.org"))
            .unwrap()
    }

    /// The IMAP account `settings` describes.
    fn imap(settings: Option<ServerSettings>) -> ImapSettings {
        match settings {
            Some(ServerSettings::Imap(imap)) => imap,
            other => panic!("not an IMAP account: {other:?}"),
        }
    }

    fn records(kind: u16, data: &[&str]) -> Reply {
        let records: Vec<String> = data
            .iter()
            .map(|data| format!(r#"{{"name":"x.","type":{kind},"TTL":60,"data":"{data}"}}"#))
            .collect();
        Reply::Document(format!(
            r#"{{"Status":0,"AD":false,"Answer":[{}]}}"#,
            records.join(",")
        ))
    }

    fn srv_url(label: &str) -> String {
        doh(&format!("{label}._tcp.example.org"), "SRV")
    }

    fn jmap_challenge() -> Reply {
        Reply::Status {
            status: 401,
            url: Some("https://jmap.example.org/session".into()),
            authenticate: Some("Basic realm=jmap".into()),
            body: None,
        }
    }

    fn rfc6186(script: Script) -> Script {
        script
            .reply(
                &srv_url("_imaps"),
                records(33, &["0 1 993 imap.srv.example.org."]),
            )
            .reply(
                &srv_url("_submissions"),
                records(33, &["0 1 465 smtp.srv.example.org."]),
            )
    }

    /// Every URL asked when no source has anything: each fails to connect.
    fn full_chain() -> Vec<String> {
        vec![
            OWN.into(),
            WELL_KNOWN.into(),
            ISPDB.into(),
            JMAP.into(),
            srv_url("_jmap"),
            srv_url("_imaps"),
            srv_url("_imap"),
            srv_url("_pop3s"),
            srv_url("_pop3"),
            doh("example.org", "MX"),
            AUTODISCOVER.into(),
        ]
    }

    #[test]
    fn built_in_providers_answer_without_a_request() {
        let script = Script::default();
        let discovery = discovery(&script);
        let found = |text: &str| discovery.discover(&address(text)).unwrap().unwrap();

        for domain in ["gmail.com", "googlemail.com"] {
            assert_eq!(found(&format!("ann@{domain}")), ServerSettings::Gmail);
        }

        let ServerSettings::Imap(outlook) = found("ann@Hotmail.com") else {
            panic!("outlook");
        };
        assert_eq!(outlook.incoming.host, "outlook.office365.com");
        assert_eq!(outlook.outgoing.host, "smtp-mail.outlook.com");
        assert_eq!(outlook.outgoing.security, Security::StartTls);
        assert_eq!(outlook.auth, Auth::OAuth2(OAuthProvider::Microsoft));

        for domain in ["yahoo.com", "aol.com"] {
            let ServerSettings::Imap(yahoo) = found(&format!("ann@{domain}")) else {
                panic!("{domain}");
            };
            assert_eq!(yahoo.auth, Auth::OAuth2(OAuthProvider::Yahoo), "{domain}");
        }

        let ServerSettings::Imap(icloud) = found("Ann@iCloud.com") else {
            panic!("icloud");
        };
        assert_eq!(icloud.auth, Auth::Password);
        assert_eq!(icloud.username, "Ann");

        let ServerSettings::Jmap(fastmail) = found("ann@fastmail.com") else {
            panic!("fastmail");
        };
        assert_eq!(
            fastmail.session_url,
            "https://api.fastmail.com/jmap/session"
        );
        assert_eq!(fastmail.auth, Auth::Token);
        assert_eq!(fastmail.username, "ann@fastmail.com");

        let ServerSettings::Imap(mailbox) = found("ann@mailbox.org") else {
            panic!("mailbox.org");
        };
        assert_eq!(mailbox.auth, Auth::Password);
        assert_eq!(mailbox.sieve.map(|sieve| sieve.port), Some(4190));

        assert!(script.asked().is_empty());
    }

    #[test]
    fn sources_are_asked_in_order_until_one_has_settings() {
        let script = Script::default()
            .reply(OWN, Reply::Nothing)
            .reply(WELL_KNOWN, Reply::Document(config("wellknown.example.org")))
            .reply(ISPDB, Reply::Document(config("ispdb.example.org")));
        let settings = imap(discover(&script));
        assert_eq!(settings.incoming.host, "imap.wellknown.example.org");
        assert_eq!(settings.outgoing.security, Security::StartTls);
        assert_eq!(settings.auth, Auth::Password);
        assert_eq!(script.asked(), [OWN, WELL_KNOWN]);
    }

    #[test]
    fn the_domains_own_server_wins() {
        let script = Script::default().reply(OWN, Reply::Document(config("own.example.org")));
        let settings = imap(discover(&script));
        assert_eq!(settings.incoming.host, "imap.own.example.org");
        assert_eq!(script.asked(), [OWN]);
    }

    #[test]
    fn a_workspace_document_offering_google_oauth_prefers_the_gmail_api() {
        let config = config("gmail.com").replace(
            "<username>",
            "<authentication>OAuth2</authentication><username>",
        );
        let script = Script::default().reply(OWN, Reply::Document(config));
        assert_eq!(discover(&script), Some(ServerSettings::Gmail));
        assert_eq!(script.asked(), [OWN]);
    }

    #[test]
    fn unusable_documents_fall_through_to_the_next_source() {
        let script = Script::default()
            .reply(OWN, Reply::Document("<html>soft 404</html>".into()))
            .reply(WELL_KNOWN, Reply::Unreachable)
            .reply(ISPDB, Reply::Document(config("ispdb.example.org")));
        let settings = imap(discover(&script));
        assert_eq!(settings.incoming.host, "imap.ispdb.example.org");
        assert_eq!(script.asked(), [OWN, WELL_KNOWN, ISPDB]);
    }

    #[test]
    fn thunderbirds_database_comes_before_jmap() {
        let script = Script::default()
            .reply(ISPDB, Reply::Document(config("ispdb.example.org")))
            .reply(JMAP, jmap_challenge());
        assert_eq!(
            imap(discover(&script)).incoming.host,
            "imap.ispdb.example.org"
        );
        assert!(!script.asked().contains(&JMAP.to_owned()));
    }

    #[test]
    fn jmap_comes_before_srv_records() {
        let script = rfc6186(Script::default()).reply(JMAP, jmap_challenge());
        let Some(ServerSettings::Jmap(jmap)) = discover(&script) else {
            panic!("expected JMAP");
        };
        assert_eq!(jmap.session_url, "https://jmap.example.org/session");
        assert_eq!(jmap.username, "ann@example.org");
        assert_eq!(jmap.auth, Auth::Password);
        assert!(!script.asked().contains(&srv_url("_imaps")));
    }

    #[test]
    fn a_jmap_srv_record_is_followed() {
        let script = Script::default()
            .reply(
                &srv_url("_jmap"),
                records(33, &["0 1 443 jmap.example.org."]),
            )
            .reply(
                "https://jmap.example.org/.well-known/jmap",
                jmap_challenge(),
            );
        let Some(ServerSettings::Jmap(jmap)) = discover(&script) else {
            panic!("expected JMAP");
        };
        assert_eq!(jmap.session_url, "https://jmap.example.org/session");
    }

    #[test]
    fn srv_records_come_before_the_mail_exchanger() {
        let script = rfc6186(Script::default()).reply(
            &doh("example.org", "MX"),
            records(15, &["10 aspmx.l.google.com."]),
        );
        let settings = imap(discover(&script));
        assert_eq!(settings.incoming.host, "imap.srv.example.org");
        assert_eq!(settings.outgoing.host, "smtp.srv.example.org");
        assert_eq!(settings.outgoing.security, Security::Tls);
        assert_eq!(settings.username, "ann@example.org");
        assert!(!script.asked().contains(&doh("example.org", "MX")));
    }

    #[test]
    fn a_google_workspace_domain_is_recognised_by_its_mx() {
        let script = Script::default().reply(
            &doh("example.org", "MX"),
            records(15, &["5 alt1.aspmx.l.google.com.", "1 aspmx.l.google.com."]),
        );
        assert_eq!(discover(&script), Some(ServerSettings::Gmail));
        // The built-in table answered: Thunderbird's database was not asked
        // for Google, nor was Microsoft.
        let asked = script.asked();
        assert!(!asked.iter().any(|url| url.contains("google.com")));
        assert!(!asked.contains(&AUTODISCOVER.to_owned()));
    }

    #[test]
    fn a_microsoft_365_domain_is_recognised_by_its_mx() {
        let script = Script::default().reply(
            &doh("example.org", "MX"),
            records(15, &["0 example-org.mail.protection.outlook.com."]),
        );
        let settings = imap(discover(&script));
        assert_eq!(settings.incoming.host, "outlook.office365.com");
        assert_eq!(settings.auth, Auth::OAuth2(OAuthProvider::Microsoft));
        assert!(!script.asked().contains(&AUTODISCOVER.to_owned()));
    }

    #[test]
    fn a_fastmail_custom_domain_is_reached_over_jmap() {
        let script = Script::default().reply(
            &doh("example.org", "MX"),
            records(
                15,
                &[
                    "10 in1-smtp.messagingengine.com.",
                    "20 in2-smtp.messagingengine.com.",
                ],
            ),
        );
        let Some(ServerSettings::Jmap(jmap)) = discover(&script) else {
            panic!("expected JMAP");
        };
        assert_eq!(jmap.session_url, "https://api.fastmail.com/jmap/session");
        assert_eq!(jmap.auth, Auth::Token);
        assert_eq!(jmap.username, "ann@example.org");
    }

    #[test]
    fn an_unknown_mail_exchanger_is_looked_up_by_its_registrable_domain() {
        let hoster = "https://autoconfig.thunderbird.net/v1.1/mailhoster.co.uk";
        let script = Script::default()
            .reply(
                &doh("example.org", "MX"),
                records(
                    15,
                    &[
                        "10 mx1.eu.mailhoster.co.uk.",
                        "10 mx2.us.mailhoster.co.uk.",
                        // Not the best preference: a backup filter.
                        "50 mx.filter.example.net.",
                    ],
                ),
            )
            .reply(hoster, Reply::Document(config("mailhoster.co.uk")));
        let settings = imap(discover(&script));
        assert_eq!(settings.incoming.host, "imap.mailhoster.co.uk");
        let asked = script.asked();
        let lookups: Vec<&str> = asked
            .iter()
            .map(String::as_str)
            .filter(|url| url.contains("thunderbird.net") && *url != ISPDB)
            .collect();
        assert_eq!(lookups, [hoster]);
    }

    #[test]
    fn mx_lookups_skip_the_own_domain_and_are_bounded() {
        let hosts: Vec<String> = ["example.org", "a.net", "b.net", "c.net", "d.net", "e.net"]
            .iter()
            .map(|site| format!("10 mx.{site}."))
            .collect();
        let borrowed: Vec<&str> = hosts.iter().map(String::as_str).collect();
        let script = Script::default()
            .reply(&doh("example.org", "MX"), records(15, &borrowed))
            .reply(AUTODISCOVER, Reply::Nothing);
        assert_eq!(discover(&script), None);
        let asked = script.asked();
        let lookups: Vec<&str> = asked
            .iter()
            .map(String::as_str)
            .filter(|url| url.contains("thunderbird.net") && *url != ISPDB)
            .collect();
        // `example.org` was asked as ISPDB already; three others follow.
        assert_eq!(lookups.len(), MX_SITES);
        assert!(!lookups.iter().any(|url| url.ends_with("/example.org")));
    }

    #[test]
    fn a_null_mx_leads_nowhere() {
        let script = Script::default().reply(&doh("example.org", "MX"), records(15, &["0 ."]));
        assert_eq!(discover(&script), None);
    }

    #[test]
    fn microsoft_autodiscover_is_the_last_resort() {
        let script = Script::default().reply(
            AUTODISCOVER,
            Reply::Document(
                r#"{"Protocol":"AutodiscoverV1","Url":"https://outlook.office365.com/autodiscover/autodiscover.xml"}"#
                    .into(),
            ),
        );
        let settings = imap(discover(&script));
        assert_eq!(settings.incoming.host, "outlook.office365.com");
        assert_eq!(settings.auth, Auth::OAuth2(OAuthProvider::Microsoft));
        assert_eq!(settings.username, "ann@example.org");
        assert_eq!(script.asked(), full_chain());
    }

    #[test]
    fn pop3_is_returned_only_when_nothing_better_exists() {
        // The domain's own document lists only POP3; ISPDB has IMAP.
        let script = Script::default()
            .reply(OWN, Reply::Document(pop3_config("own.example.org")))
            .reply(ISPDB, Reply::Document(config("ispdb.example.org")));
        assert_eq!(
            imap(discover(&script)).incoming.host,
            "imap.ispdb.example.org"
        );

        // JMAP and SRV IMAP also beat a POP3 document.
        let script =
            rfc6186(Script::default()).reply(OWN, Reply::Document(pop3_config("own.example.org")));
        assert_eq!(
            imap(discover(&script)).incoming.host,
            "imap.srv.example.org"
        );

        // With nothing else, the first POP3 offer is used.
        let script = Script::default()
            .reply(OWN, Reply::Document(pop3_config("own.example.org")))
            .reply(ISPDB, Reply::Document(pop3_config("ispdb.example.org")));
        let Some(ServerSettings::Pop3(pop3)) = discover(&script) else {
            panic!("expected POP3");
        };
        assert_eq!(pop3.incoming.host, "pop.own.example.org");
        assert_eq!(pop3.incoming.port, 995);
        assert!(pop3.leave_on_server);
        assert_eq!(script.asked(), full_chain());
    }

    #[test]
    fn srv_pop3_is_a_candidate_too() {
        let script = Script::default()
            .reply(
                &srv_url("_pop3s"),
                records(33, &["0 1 995 pop.example.org."]),
            )
            .reply(
                &srv_url("_submissions"),
                records(33, &["0 1 465 smtp.example.org."]),
            );
        let Some(ServerSettings::Pop3(pop3)) = discover(&script) else {
            panic!("expected POP3");
        };
        assert_eq!(pop3.incoming.host, "pop.example.org");
        // The search went on to the later sources before settling.
        assert!(script.asked().contains(&AUTODISCOVER.to_owned()));
    }

    #[test]
    fn without_dns_no_dns_question_is_asked() {
        let script = Script::default().reply(OWN, Reply::Nothing);
        let found = Autoconfig::with_fetcher(Box::new(script.clone()))
            .without_dns()
            .discover(&address("ann@example.org"))
            .unwrap();
        assert_eq!(found, None);
        assert_eq!(script.asked(), [OWN, WELL_KNOWN, ISPDB, JMAP, AUTODISCOVER]);
    }

    #[test]
    fn the_default_resolver_is_cloudflares() {
        let script = Script::default();
        drop(
            Autoconfig::with_fetcher(Box::new(script.clone()))
                .discover(&address("ann@example.org")),
        );
        assert!(script.asked().contains(&format!(
            "{}?name=example.org&type=MX",
            Autoconfig::DEFAULT_RESOLVER
        )));
    }

    #[test]
    fn a_bad_resolver_url_is_refused() {
        for bad in [
            "http://dns.example.net/q",
            "https://dns.example.net/q?a=b",
            "nonsense",
        ] {
            assert!(
                Autoconfig::with_fetcher(Box::new(Script::default()))
                    .with_resolver(bad)
                    .is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn nothing_anywhere_is_none_not_an_error() {
        let mut script = Script::default();
        for url in full_chain() {
            script = script.reply(&url, Reply::Nothing);
        }
        assert_eq!(discover(&script), None);
        assert_eq!(script.asked(), full_chain());
    }

    #[test]
    fn one_answering_source_makes_nothing_found_a_plain_none() {
        // The usual case for a small domain: its hosts do not resolve, but
        // Thunderbird's database answers 404.
        let script = Script::default().reply(ISPDB, Reply::Nothing);
        assert_eq!(discover(&script), None);
    }

    #[test]
    fn all_sources_unreachable_is_an_error() {
        let script = Script::default();
        let error = discovery(&script)
            .discover(&address("ann@example.org"))
            .unwrap_err();
        assert!(error.to_string().contains("connection refused"), "{error}");
        assert_eq!(script.asked(), full_chain());
    }

    #[test]
    fn internationalised_domains_make_no_requests() {
        let script = Script::default();
        let found = discovery(&script)
            .discover(&address("ann@bücher.example"))
            .unwrap();
        assert_eq!(found, None);
        assert!(script.asked().is_empty());
    }

    #[test]
    fn the_address_is_escaped_in_the_query() {
        let script = Script::default();
        drop(discovery(&script).discover(&address("a+b@example.org")));
        assert_eq!(
            script.asked().first().map(String::as_str),
            Some(
                "https://autoconfig.example.org/mail/config-v1.1.xml?emailaddress=a%2Bb%40example.org"
            )
        );
    }
}
