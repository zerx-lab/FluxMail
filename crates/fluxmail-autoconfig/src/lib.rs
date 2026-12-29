//! Mail server discovery: what an address's servers are and how to sign in
//! to them, over IMAP, POP3, JMAP or the Gmail API.
//!
//! [`Autoconfig`] asks, in order, until one source answers with settings:
//!
//! 1. the built-in providers (offline): Gmail over its API; Outlook.com,
//!    Yahoo, AOL and Yandex with OAuth 2.0; Fastmail over JMAP with OAuth
//!    2.0; iCloud and the Chinese providers with a password;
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
//! 8. Exchange Autodiscover (POX), asked without credentials, which servers
//!    that imitate Exchange answer: `https://<domain>/autodiscover/autodiscover.xml`,
//!    `https://autodiscover.<domain>/autodiscover/autodiscover.xml`, the HTTPS
//!    URL that `http://autodiscover.<domain>/autodiscover/autodiscover.xml`
//!    redirects to (which must be on the domain's own site, like the servers
//!    its answer names, as plain HTTP proves nothing), then the host of the
//!    `_autodiscover._tcp.<domain>` SRV record;
//! 9. Microsoft Autodiscover v2, which tells whether the domain is on
//!    Microsoft 365.
//!
//! IMAP is preferred over POP3: a POP3 account is returned only when no
//! source has anything better, so it comes last whichever source found it.
//! Only encrypted servers are returned. A password account is offered
//! where the servers take one; OAuth 2.0 where the provider is known and
//! the servers offer it. An IMAP account found by any of the sources
//! after the built-in providers also gets the domain's ManageSieve server,
//! from the `_sieve._tcp.<domain>` SRV record (RFC 5804 §1.8).
//!
//! An internationalised domain is looked up by its ASCII form (UTS #46,
//! punycode); the address stays as written for the login name.
//!
//! # Privacy
//!
//! Steps 5 to 8 and the ManageSieve lookup ask DNS, which has no portable
//! synchronous API: no resolver crate fits every platform FluxMail ships
//! on without an async runtime. Questions go to DNS-over-HTTPS resolvers
//! instead ([`Autoconfig::DEFAULT_RESOLVERS`]: Cloudflare, then Google, then
//! AliDNS when the one before cannot be reached; replaceable with
//! [`Autoconfig::with_resolvers`]). A resolver sees the domain of the
//! address (not the part before the `@`) and is trusted for the answers;
//! SRV answers naming a host outside the address's own domain are refused
//! unless the resolver validated them with DNSSEC. [`Autoconfig::without_dns`]
//! drops these steps.
//!
//! The other sources see the domain too (the domain's own servers, and
//! Thunderbird's database), and the first of them also the whole address.
//! Steps 8 and 9 send the whole address to the servers they ask, to Microsoft
//! in the last, which is why it is last.
//!
//! Every host and port from the network is validated: fully qualified
//! names or public IPv4 addresses only, ports 1 to 65535, session URLs
//! plain HTTPS.

mod dns;
mod fetch;
mod jmap;
mod microsoft;
mod parse;
mod pox;
mod presets;
mod srv;
mod tally;
mod template;
#[cfg(test)]
mod testing;
mod valid;

use std::time::Duration;

use fluxmail_engine::{Discovery, DiscoveryError};
use fluxmail_net::Network;
use fluxmail_proto::{
    Auth, EmailAddress, GmailSettings, GraphSettings, OAuthProvider, ServerSettings,
};

pub use crate::dns::InvalidResolver;
use crate::dns::Resolver;
use crate::fetch::{Fetch, Https, Unreachable};
use crate::srv::Random;
use crate::tally::Tally;
use crate::template::{Identity, percent_encode};

/// How many registrable domains of a domain's mail exchangers are looked up
/// in Thunderbird's database.
const MX_SITES: usize = 3;

/// Finds server settings from built-in providers, published autoconfig
/// documents, DNS and the providers' own discovery services.
pub struct Autoconfig {
    fetcher: Box<dyn Fetch>,
    /// The DNS-over-HTTPS resolvers, in the order to ask; `None` turns the
    /// DNS sources off. Never an empty list.
    resolvers: Option<Vec<String>>,
    /// The draw for choosing among SRV records of equal priority.
    random: Box<Random>,
}

impl Autoconfig {
    /// How long one HTTP request may take, redirects included.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

    /// The DNS-over-HTTPS JSON resolvers asked for SRV and MX records, in
    /// order: Cloudflare, Google and AliDNS. The next is asked only when the
    /// exchange with the one before fails.
    ///
    /// DNSPod (`doh.pub`) is not among them: its JSON API answers `400` to
    /// SRV questions.
    pub const DEFAULT_RESOLVERS: &'static [&'static str] = &[
        "https://cloudflare-dns.com/dns-query",
        "https://dns.google/resolve",
        "https://dns.alidns.com/resolve",
    ];

    /// Discovery whose requests (documents and DNS over HTTPS) run through
    /// `network`: its proxy, trusted certificate authorities and pins.
    pub fn new(network: &Network) -> Self {
        Self::with_timeout(network, Self::DEFAULT_TIMEOUT)
    }

    /// Like [`Autoconfig::new`] with `timeout` as the limit for each HTTP
    /// request. A lookup makes its requests one after another, up to a
    /// dozen when no early source answers.
    pub fn with_timeout(network: &Network, timeout: Duration) -> Self {
        Self::with_fetcher(Box::new(Https::new(network, timeout)))
    }

    /// Asks only the DNS-over-HTTPS resolver at `url` (the JSON API
    /// Cloudflare and Google serve, `application/dns-json`) for SRV and MX
    /// records. `url` must be `https://host[:port]/path` without a query.
    pub fn with_resolver(self, url: &str) -> Result<Self, InvalidResolver> {
        self.with_resolvers(&[url])
    }

    /// Asks the DNS-over-HTTPS resolvers at `urls` (see
    /// [`Autoconfig::with_resolver`] for the form), the first one that can
    /// be reached. A resolver that answers, even with "no such name", is
    /// believed; the next one is asked only when the exchange fails (no
    /// connection, TLS error, timeout). `urls` must not be empty.
    ///
    /// A resolver has to answer SRV questions in the JSON API: DNSPod's
    /// (`doh.pub`) does not.
    pub fn with_resolvers(mut self, urls: &[&str]) -> Result<Self, InvalidResolver> {
        dns::check_all(urls)?;
        self.resolvers = Some(urls.iter().map(|url| (*url).to_owned()).collect());
        Ok(self)
    }

    /// Skips every source that needs DNS: SRV records (RFC 6186, JMAP,
    /// Autodiscover, ManageSieve) and the mail exchanger lookup. The
    /// domain's own servers, Thunderbird's database and the providers'
    /// services are still asked.
    #[must_use]
    pub fn without_dns(mut self) -> Self {
        self.resolvers = None;
        self
    }

    fn with_fetcher(fetcher: Box<dyn Fetch>) -> Self {
        Self {
            fetcher,
            resolvers: Some(
                Self::DEFAULT_RESOLVERS
                    .iter()
                    .map(|url| (*url).to_owned())
                    .collect(),
            ),
            random: Box::new(srv::system_random),
        }
    }
}

/// Every network source failed before any of them could answer.
#[derive(Debug, thiserror::Error)]
#[error("no autoconfig server could be reached; last failure: {0}")]
struct NoSourceReachable(Unreachable);

impl Discovery for Autoconfig {
    /// The most likely settings first; Microsoft 365 and Outlook.com offer
    /// Graph before IMAP.
    ///
    /// Graph comes first because it needs no IMAP or SMTP AUTH access
    /// enabled on the mailbox or tenant (Microsoft documents SMTP AUTH as
    /// off where security defaults apply), works for personal and
    /// organizational accounts alike, and carries the mailbox settings
    /// later features need. IMAP with OAuth 2.0 stays as the second choice
    /// for tenants whose consent policy blocks the Graph permissions.
    fn discover(&self, address: &EmailAddress) -> Result<Vec<ServerSettings>, DiscoveryError> {
        let (best, password) = self.search(address)?;
        Ok(candidates(best, password))
    }

    /// CardDAV candidates for the address's domain and, when its mail server
    /// is on another domain, that domain too: documented provider presets,
    /// Mozilla autoconfig/ISPDB `<addressBook type="carddav">` URLs, RFC 6764
    /// `_carddavs._tcp` SRV with its TXT `path=`, and each domain's `https`
    /// root (whose `/.well-known/carddav` the CardDAV connector tries).
    fn card_dav_urls(
        &self,
        address: &EmailAddress,
        mail_host: Option<&str>,
    ) -> Result<Vec<String>, DiscoveryError> {
        Ok(self.find_card_dav(address, mail_host))
    }
}

/// The settings to offer for the one `best` answer: a Microsoft IMAP
/// preset gets the Graph alternative in front of it, and settings that sign
/// in with an OAuth 2.0 server of the person's own are followed by the
/// `password` ones the document also accepts.
fn candidates(
    best: Option<ServerSettings>,
    password: Option<ServerSettings>,
) -> Vec<ServerSettings> {
    match best {
        Some(imap @ ServerSettings::Imap(_))
            if imap.auth() == Auth::OAuth2(OAuthProvider::Microsoft) =>
        {
            vec![ServerSettings::Graph(GraphSettings::default()), imap]
        }
        Some(settings) => std::iter::once(settings).chain(password).collect(),
        None => Vec::new(),
    }
}

impl Autoconfig {
    fn find_card_dav(&self, address: &EmailAddress, mail_host: Option<&str>) -> Vec<String> {
        let Some(identity) = Identity::new(address) else {
            return Vec::new();
        };
        let mut domains: Vec<String> = Vec::new();
        if valid::is_host(identity.domain()) {
            domains.push(identity.domain().to_owned());
        }
        if let Some(host) = mail_host {
            let host = host.trim().to_ascii_lowercase();
            let domain = valid::registrable(&host)
                .unwrap_or(host.as_str())
                .to_owned();
            if valid::is_host(&domain)
                && !domains
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(&domain))
            {
                domains.push(domain);
            }
        }
        let fetch = &*self.fetcher;
        let bases: Option<Vec<&str>> = self
            .resolvers
            .as_ref()
            .map(|urls| urls.iter().map(String::as_str).collect());
        let resolver = bases.as_deref().map(|bases| Resolver::new(fetch, bases));
        let mut tally = Tally::default();
        let mut candidates = Vec::new();
        // (a) Built-in providers: an authoritative preset skips the network
        // lookups for that domain; its well-known root stays as a fallback.
        let presets: Vec<bool> = domains
            .iter()
            .map(|domain| {
                if let Some(url) = presets::carddav(domain) {
                    push_unique(&mut candidates, url);
                    true
                } else {
                    false
                }
            })
            .collect();
        // (b) Published autoconfig documents and Thunderbird's database.
        for (domain, preset) in domains.iter().zip(&presets) {
            if *preset {
                continue;
            }
            for url in document_urls_for(domain, identity.address()) {
                let Some(document) = tally.note(fetch::document(fetch, &url)) else {
                    continue;
                };
                if let Some(server) = parse::carddav(&document, &identity) {
                    push_unique(&mut candidates, server);
                    break;
                }
            }
        }
        // (c) DNS SRV (RFC 6764), `_carddavs._tcp` and its TXT path.
        if let Some(resolver) = resolver.as_ref() {
            for (domain, preset) in domains.iter().zip(&presets) {
                if *preset {
                    continue;
                }
                if let Some(server) = srv::carddav(resolver, domain, &*self.random, &mut tally) {
                    push_unique(&mut candidates, server);
                }
            }
        }
        // (d) Each domain's well-known fallback: the connector tries
        // `/.well-known/carddav` on the host of the URL it is given.
        for domain in &domains {
            push_unique(&mut candidates, format!("https://{domain}"));
        }
        candidates
    }

    /// The single most likely settings for `address`, from the first source
    /// that has any.
    #[cfg(test)]
    fn best(&self, address: &EmailAddress) -> Result<Option<ServerSettings>, DiscoveryError> {
        self.search(address).map(|(best, _)| best)
    }

    /// The most likely settings for `address` and, for an OAuth 2.0 server
    /// the document describes, the password sign-in to the same servers.
    fn search(
        &self,
        address: &EmailAddress,
    ) -> Result<(Option<ServerSettings>, Option<ServerSettings>), DiscoveryError> {
        let Some(identity) = Identity::new(address) else {
            return Ok((None, None));
        };
        if let Some(settings) = presets::lookup(&identity) {
            return Ok((Some(settings), None));
        }
        let domain = identity.domain();
        if !valid::is_host(domain) {
            return Ok((None, None));
        }

        let fetch = &*self.fetcher;
        let bases: Option<Vec<&str>> = self
            .resolvers
            .as_ref()
            .map(|urls| urls.iter().map(String::as_str).collect());
        let resolver = bases.as_deref().map(|bases| Resolver::new(fetch, bases));
        let mut search = Search {
            fetch,
            resolver: resolver.as_ref(),
            random: &*self.random,
            identity: &identity,
            tally: Tally::default(),
            pop3: None,
            password: None,
        };
        match search.run() {
            Some(settings) => {
                let settings = search.with_sieve(settings);
                let password = search.password_for(&settings);
                Ok((Some(settings), password))
            }
            None => match search.tally.into_failure() {
                Some(failure) => Err(DiscoveryError::new(NoSourceReachable(failure))),
                None => Ok((None, None)),
            },
        }
    }
}

/// One discovery run: the sources in order, with what they learned.
struct Search<'a> {
    fetch: &'a dyn Fetch,
    resolver: Option<&'a Resolver<'a>>,
    random: &'a Random,
    identity: &'a Identity<'a>,
    tally: Tally,
    /// The first POP3 account a source offered, kept in case nothing better
    /// turns up.
    pop3: Option<ServerSettings>,
    /// The password sign-in a document offered next to OAuth 2.0 at a
    /// server of its own.
    password: Option<ServerSettings>,
}

impl Search<'_> {
    fn run(&mut self) -> Option<ServerSettings> {
        let stages: [fn(&mut Self) -> Option<ServerSettings>; 6] = [
            Self::documents,
            Self::jmap,
            Self::srv,
            Self::mx,
            Self::autodiscover,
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
                Some(ServerSettings::Gmail(GmailSettings::default()))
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
        let parsed = parse::parse(&document, self.identity)?;
        if let Some(password) = parsed.password {
            self.password.get_or_insert(password);
        }
        Some(parsed.settings)
    }

    /// The password sign-in kept for `settings`, when it is to the servers
    /// `settings` signs in to with OAuth 2.0, with the sieve server of
    /// `settings`.
    fn password_for(&mut self, settings: &ServerSettings) -> Option<ServerSettings> {
        let password = self.password.take()?;
        match (settings, password) {
            (ServerSettings::Imap(oauth), ServerSettings::Imap(mut password))
                if (&oauth.incoming, &oauth.outgoing)
                    == (&password.incoming, &password.outgoing) =>
            {
                password.sieve.clone_from(&oauth.sieve);
                Some(ServerSettings::Imap(password))
            }
            (ServerSettings::Pop3(oauth), ServerSettings::Pop3(password))
                if (&oauth.incoming, &oauth.outgoing)
                    == (&password.incoming, &password.outgoing) =>
            {
                Some(ServerSettings::Pop3(password))
            }
            _ => None,
        }
    }

    fn jmap(&mut self) -> Option<ServerSettings> {
        jmap::discover(
            self.fetch,
            self.resolver,
            self.random,
            self.identity,
            &mut self.tally,
        )
    }

    fn srv(&mut self) -> Option<ServerSettings> {
        srv::discover(self.resolver?, self.identity, self.random, &mut self.tally)
    }

    /// An IMAP account without a ManageSieve server gets the one the domain
    /// advertises. The lookup never fails the discovery: the account works
    /// without it.
    fn with_sieve(&mut self, settings: ServerSettings) -> ServerSettings {
        match settings {
            ServerSettings::Imap(mut imap) if imap.sieve.is_none() => {
                if let Some(resolver) = self.resolver {
                    imap.sieve = srv::sieve(
                        resolver,
                        self.identity.domain(),
                        self.random,
                        &mut self.tally,
                    );
                }
                ServerSettings::Imap(imap)
            }
            other => other,
        }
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

    /// Exchange Autodiscover (POX) on the domain's own servers.
    fn autodiscover(&mut self) -> Option<ServerSettings> {
        pox::discover(
            self.fetch,
            self.resolver,
            self.random,
            self.identity,
            &mut self.tally,
        )
    }
}

fn ispdb_url(domain: &str) -> String {
    format!("https://autoconfig.thunderbird.net/v1.1/{domain}")
}

/// The domain's own autoconfig documents, then Thunderbird's database.
fn document_urls(identity: &Identity<'_>) -> [String; 3] {
    document_urls_for(identity.domain(), identity.address())
}

fn document_urls_for(domain: &str, address: &str) -> [String; 3] {
    [
        format!(
            "https://autoconfig.{domain}/mail/config-v1.1.xml?emailaddress={}",
            percent_encode(address)
        ),
        format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
        ispdb_url(domain),
    ]
}

fn push_unique(candidates: &mut Vec<String>, url: impl Into<String>) {
    let url = url.into();
    if !candidates.iter().any(|known| known == &url) {
        candidates.push(url);
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{Endpoint, ImapSettings, Security};

    use super::*;
    use crate::testing::{RESOLVER, Reply, Script, doh, doh_at};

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
        let mut discovery = Autoconfig::with_fetcher(Box::new(script.clone()))
            .with_resolver(RESOLVER)
            .unwrap();
        discovery.random = Box::new(|_| 0);
        discovery
    }

    fn discover(script: &Script) -> Option<ServerSettings> {
        discovery(script).best(&address("ann@example.org")).unwrap()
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

    const POX: &str = "https://example.org/autodiscover/autodiscover.xml";
    const POX_HOST: &str = "https://autodiscover.example.org/autodiscover/autodiscover.xml";
    const POX_PROBE: &str = "http://autodiscover.example.org/autodiscover/autodiscover.xml";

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
            POX.into(),
            POX_HOST.into(),
            POX_PROBE.into(),
            srv_url("_autodiscover"),
            AUTODISCOVER.into(),
        ]
    }

    #[test]
    fn an_ispdb_oauth2_element_offers_the_custom_provider_then_the_password() {
        let document = r#"<clientConfig><emailProvider id="example.org">
            <incomingServer type="imap"><hostname>imap.example.org</hostname><port>993</port>
              <socketType>SSL</socketType><username>%EMAILADDRESS%</username>
              <authentication>OAuth2</authentication>
              <authentication>password-cleartext</authentication></incomingServer>
            <outgoingServer type="smtp"><hostname>smtp.example.org</hostname><port>587</port>
              <socketType>STARTTLS</socketType><username>%EMAILADDRESS%</username>
              <authentication>OAuth2</authentication>
              <authentication>password-cleartext</authentication></outgoingServer>
            <oAuth2><issuer>id.example.org</issuer><scope>mail</scope>
              <authURL>https://id.example.org/authorize</authURL>
              <tokenURL>https://id.example.org/token</tokenURL></oAuth2>
            </emailProvider></clientConfig>"#;
        let script = Script::default().reply(ISPDB, Reply::Document(document.to_owned()));
        let found = discovery(&script)
            .discover(&address("ann@example.org"))
            .unwrap();
        let [ServerSettings::Imap(oauth), ServerSettings::Imap(password)] = found.as_slice() else {
            panic!("expected OAuth 2.0 then password: {found:?}");
        };
        let Auth::OAuth2(OAuthProvider::Custom(custom)) = &oauth.auth else {
            panic!("not custom: {:?}", oauth.auth);
        };
        assert_eq!(custom.issuer.as_deref(), Some("https://id.example.org"));
        assert_eq!(custom.token_endpoint, "https://id.example.org/token");
        assert_eq!(password.auth, Auth::Password);
        assert_eq!(password.incoming, oauth.incoming);
        assert_eq!(password.outgoing, oauth.outgoing);
    }

    #[test]
    fn built_in_providers_answer_without_a_request() {
        let script = Script::default();
        let discovery = discovery(&script);
        let found = |text: &str| discovery.best(&address(text)).unwrap().unwrap();

        for domain in ["gmail.com", "googlemail.com"] {
            assert_eq!(
                found(&format!("ann@{domain}")),
                ServerSettings::Gmail(GmailSettings::default())
            );
        }

        let ServerSettings::Imap(outlook) = found("ann@Hotmail.com") else {
            panic!("outlook");
        };
        assert_eq!(outlook.incoming.host, "outlook.office365.com");
        assert_eq!(outlook.outgoing.host, "smtp-mail.outlook.com");
        assert_eq!(outlook.outgoing.security, Security::StartTls);
        assert_eq!(outlook.auth, Auth::OAuth2(OAuthProvider::Microsoft));

        for (domain, provider) in [
            ("yahoo.com", OAuthProvider::Yahoo),
            ("aol.com", OAuthProvider::Aol),
            ("yandex.com", OAuthProvider::Yandex),
            ("yandex.ru", OAuthProvider::Yandex),
        ] {
            let ServerSettings::Imap(imap) = found(&format!("ann@{domain}")) else {
                panic!("{domain}");
            };
            assert_eq!(imap.auth, Auth::OAuth2(provider), "{domain}");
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
        assert_eq!(fastmail.auth, Auth::OAuth2(OAuthProvider::Fastmail));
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
        assert_eq!(
            script.asked(),
            [OWN.to_owned(), WELL_KNOWN.to_owned(), srv_url("_sieve")]
        );
    }

    #[test]
    fn the_domains_own_server_wins() {
        let script = Script::default().reply(OWN, Reply::Document(config("own.example.org")));
        let settings = imap(discover(&script));
        assert_eq!(settings.incoming.host, "imap.own.example.org");
        assert_eq!(script.asked(), [OWN.to_owned(), srv_url("_sieve")]);
    }

    #[test]
    fn a_workspace_document_offering_google_oauth_prefers_the_gmail_api() {
        let config = config("gmail.com").replace(
            "<username>",
            "<authentication>OAuth2</authentication><username>",
        );
        let script = Script::default().reply(OWN, Reply::Document(config));
        assert_eq!(
            discover(&script),
            Some(ServerSettings::Gmail(GmailSettings::default()))
        );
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
        assert_eq!(
            script.asked(),
            [
                OWN.to_owned(),
                WELL_KNOWN.to_owned(),
                ISPDB.to_owned(),
                srv_url("_sieve")
            ]
        );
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
        assert_eq!(
            discover(&script),
            Some(ServerSettings::Gmail(GmailSettings::default()))
        );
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
        assert_eq!(jmap.auth, Auth::OAuth2(OAuthProvider::Fastmail));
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
        let mut asked = full_chain();
        asked.push(srv_url("_sieve"));
        assert_eq!(script.asked(), asked);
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
        assert_eq!(pop3.retention, fluxmail_proto::Pop3Retention::Keep);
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
            .best(&address("ann@example.org"))
            .unwrap();
        assert_eq!(found, None);
        assert_eq!(
            script.asked(),
            [
                OWN,
                WELL_KNOWN,
                ISPDB,
                JMAP,
                POX,
                POX_HOST,
                POX_PROBE,
                AUTODISCOVER
            ]
        );
    }

    #[test]
    fn the_default_resolvers_are_cloudflare_google_and_alidns_in_that_order() {
        let hosts: Vec<&str> = Autoconfig::DEFAULT_RESOLVERS
            .iter()
            .filter_map(|url| valid::https_host(url))
            .collect();
        assert_eq!(
            hosts,
            ["cloudflare-dns.com", "dns.google", "dns.alidns.com"]
        );
        assert!(dns::check_all(Autoconfig::DEFAULT_RESOLVERS).is_ok());

        // With none reachable, the first question goes to each in turn.
        let script = Script::default();
        drop(Autoconfig::with_fetcher(Box::new(script.clone())).best(&address("ann@example.org")));
        let questions: Vec<String> = script
            .asked()
            .into_iter()
            .filter(|url| url.contains("name=_jmap._tcp.example.org"))
            .collect();
        let expected: Vec<String> = Autoconfig::DEFAULT_RESOLVERS
            .iter()
            .map(|base| doh_at(base, "_jmap._tcp.example.org", "SRV"))
            .collect();
        assert_eq!(questions, expected);
    }

    #[test]
    fn dns_goes_on_with_the_second_resolver_when_the_first_cannot_be_reached() {
        let (first, second) = ("https://dns1.example.net/q", "https://dns2.example.net/q");
        let script = Script::default()
            .reply(
                &doh_at(second, "_imaps._tcp.example.org", "SRV"),
                records(33, &["0 1 993 imap.srv.example.org."]),
            )
            .reply(
                &doh_at(second, "_submissions._tcp.example.org", "SRV"),
                records(33, &["0 1 465 smtp.srv.example.org."]),
            );
        let found = Autoconfig::with_fetcher(Box::new(script.clone()))
            .with_resolvers(&[first, second])
            .unwrap()
            .best(&address("ann@example.org"))
            .unwrap();
        assert_eq!(imap(found).incoming.host, "imap.srv.example.org");
        // The first resolver was tried once, for the first question; the
        // rest of the run stayed with the one that answered.
        let asked = script.asked();
        assert_eq!(asked.iter().filter(|url| url.starts_with(first)).count(), 1);
        assert!(asked.iter().any(|url| url.starts_with(second)));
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
            assert!(
                Autoconfig::with_fetcher(Box::new(Script::default()))
                    .with_resolvers(&[RESOLVER, bad])
                    .is_err(),
                "{bad}"
            );
        }
        assert!(
            Autoconfig::with_fetcher(Box::new(Script::default()))
                .with_resolvers(&[])
                .is_err()
        );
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
            .best(&address("ann@example.org"))
            .unwrap_err();
        assert!(error.to_string().contains("connection refused"), "{error}");
        assert_eq!(script.asked(), full_chain());
    }

    #[test]
    fn an_internationalised_domain_is_discovered_by_its_punycode_domain() {
        let own = "https://autoconfig.xn--bcher-kva.example/mail/config-v1.1.xml?emailaddress=ann%40b%C3%BCcher.example";
        let script = Script::default().reply(own, Reply::Document(config("bucher.example")));
        let settings = imap(
            discovery(&script)
                .best(&address("ann@bücher.example"))
                .unwrap(),
        );
        assert_eq!(settings.incoming.host, "imap.bucher.example");
        // The login is the address as written.
        assert_eq!(settings.username, "ann@bücher.example");
        assert_eq!(
            script.asked(),
            [
                own.to_owned(),
                doh("_sieve._tcp.xn--bcher-kva.example", "SRV")
            ]
        );
    }

    #[test]
    fn dns_questions_for_an_internationalised_domain_use_punycode() {
        let srv = |label: &str| doh(&format!("{label}._tcp.xn--bcher-kva.example"), "SRV");
        let script = Script::default()
            .reply(
                &srv("_imaps"),
                records(33, &["0 1 993 imap.xn--bcher-kva.example."]),
            )
            .reply(
                &srv("_submissions"),
                records(33, &["0 1 465 smtp.xn--bcher-kva.example."]),
            );
        let settings = imap(
            discovery(&script)
                .best(&address("ann@bücher.example"))
                .unwrap(),
        );
        assert_eq!(settings.incoming.host, "imap.xn--bcher-kva.example");
        assert_eq!(settings.username, "ann@bücher.example");
    }

    #[test]
    fn an_imap_account_gets_the_managesieve_server_the_domain_advertises() {
        let script = Script::default()
            .reply(OWN, Reply::Document(config("own.example.org")))
            .reply(
                &srv_url("_sieve"),
                records(33, &["0 1 4190 sieve.example.org."]),
            );
        let settings = imap(discover(&script));
        assert_eq!(
            settings.sieve,
            Some(Endpoint {
                host: "sieve.example.org".into(),
                port: 4190,
                security: Security::StartTls,
            })
        );
        assert_eq!(script.asked(), [OWN.to_owned(), srv_url("_sieve")]);
    }

    #[test]
    fn managesieve_is_left_out_without_a_trusted_record_or_without_dns() {
        // No record.
        let script = Script::default().reply(OWN, Reply::Document(config("own.example.org")));
        assert_eq!(imap(discover(&script)).sieve, None);

        // A server on another site, in an answer DNSSEC did not validate.
        let script = Script::default()
            .reply(OWN, Reply::Document(config("own.example.org")))
            .reply(
                &srv_url("_sieve"),
                records(33, &["0 1 4190 sieve.hoster.net."]),
            );
        assert_eq!(imap(discover(&script)).sieve, None);

        // DNS off: not asked.
        let script = Script::default().reply(OWN, Reply::Document(config("own.example.org")));
        let found = Autoconfig::with_fetcher(Box::new(script.clone()))
            .without_dns()
            .best(&address("ann@example.org"))
            .unwrap();
        assert_eq!(imap(found).sieve, None);
        assert_eq!(script.asked(), [OWN]);
    }

    #[test]
    fn the_address_is_escaped_in_the_query() {
        let script = Script::default();
        drop(discovery(&script).best(&address("a+b@example.org")));
        assert_eq!(
            script.asked().first().map(String::as_str),
            Some(
                "https://autoconfig.example.org/mail/config-v1.1.xml?emailaddress=a%2Bb%40example.org"
            )
        );
    }

    fn mx(host: &str) -> Reply {
        Reply::Document(format!(
            r#"{{"Status":0,"Answer":[{{"name":"x.","type":15,"TTL":60,"data":"0 {host}."}}]}}"#
        ))
    }

    fn microsoft_imap(candidate: &ServerSettings) -> bool {
        matches!(candidate, ServerSettings::Imap(_))
            && candidate.auth() == Auth::OAuth2(OAuthProvider::Microsoft)
    }

    #[test]
    fn outlook_com_offers_graph_before_imap() {
        let script = Script::default();
        let found = discovery(&script)
            .discover(&address("ann@outlook.com"))
            .unwrap();
        let [first, second] = found.as_slice() else {
            panic!("expected two candidates: {found:?}");
        };
        assert_eq!(*first, ServerSettings::Graph(GraphSettings::default()));
        assert!(microsoft_imap(second), "{second:?}");
        assert!(script.asked().is_empty());
    }

    #[test]
    fn a_microsoft_365_domain_found_by_its_exchanger_offers_graph_first() {
        let script = Script::default().reply(
            &doh("example.org", "MX"),
            mx("example-org.mail.protection.outlook.com"),
        );
        let found = discovery(&script)
            .discover(&address("ann@example.org"))
            .unwrap();
        let [first, second] = found.as_slice() else {
            panic!("expected two candidates: {found:?}");
        };
        assert_eq!(*first, ServerSettings::Graph(GraphSettings::default()));
        assert!(microsoft_imap(second), "{second:?}");
    }

    #[test]
    fn card_dav_presets_answer_without_a_request() {
        let script = Script::default();
        let discovery = discovery(&script);
        for (provider, url, fallback) in [
            (
                "yahoo.com",
                "https://carddav.address.yahoo.com",
                "https://yahoo.com",
            ),
            (
                "aol.com",
                "https://carddav.address.yahoo.com",
                "https://aol.com",
            ),
            (
                "fastmail.com",
                "https://carddav.fastmail.com",
                "https://fastmail.com",
            ),
            ("zoho.com", "https://contacts.zoho.com", "https://zoho.com"),
            (
                "yandex.ru",
                "https://carddav.yandex.ru",
                "https://yandex.ru",
            ),
            ("gmx.com", "https://carddav.gmx.com", "https://gmx.com"),
            ("gmx.net", "https://carddav.gmx.net", "https://gmx.net"),
            ("web.de", "https://carddav.web.de", "https://web.de"),
            (
                "mailbox.org",
                "https://dav.mailbox.org",
                "https://mailbox.org",
            ),
            ("posteo.de", "https://posteo.de:8443", "https://posteo.de"),
        ] {
            assert_eq!(
                discovery
                    .card_dav_urls(&address(&format!("ann@{provider}")), None)
                    .unwrap(),
                [url, fallback],
                "{provider}"
            );
        }
        assert!(script.asked().is_empty());
        // iCloud's CardDAV redirects across hosts, which the connector
        // refuses: no preset is offered for it, only the well-known root.
        assert_eq!(
            discovery
                .card_dav_urls(&address("ann@icloud.com"), None)
                .unwrap(),
            ["https://icloud.com"]
        );
    }

    #[test]
    fn card_dav_autoconfig_documents_offer_their_address_book() {
        let document = r#"<clientConfig><emailProvider id="example.org">
            <addressBook type="carddav"><url>https://dav.example.org/carddav/</url></addressBook>
        </emailProvider></clientConfig>"#;
        let script = Script::default().reply(OWN, Reply::Document(document.to_owned()));
        let urls = discovery(&script)
            .card_dav_urls(&address("ann@example.org"), None)
            .unwrap();
        assert_eq!(
            urls,
            ["https://dav.example.org/carddav/", "https://example.org"]
        );
        assert_eq!(script.asked().first().map(String::as_str), Some(OWN));
    }

    #[test]
    fn card_dav_srv_uses_the_target_port_and_txt_path() {
        let service = doh("_carddavs._tcp.example.org", "SRV");
        let txt = doh("_carddavs._tcp.example.org", "TXT");
        let script = Script::default()
            .reply(&service, records(33, &["0 1 8443 carddav.example.org."]))
            .reply(
                &txt,
                Reply::Document(
                    r#"{"Status":0,"AD":false,"Answer":[{"name":"x.","type":16,"TTL":60,"data":"\"path=/dav/\""}]}"#
                        .into(),
                ),
            );
        let urls = discovery(&script)
            .card_dav_urls(&address("ann@example.org"), None)
            .unwrap();
        assert_eq!(
            urls,
            [
                "https://carddav.example.org:8443/dav/",
                "https://example.org"
            ]
        );
    }

    #[test]
    fn card_dav_also_checks_the_mail_servers_domain() {
        // A custom domain whose mail is at Fastmail still finds Fastmail's
        // CardDAV preset through the mail host's domain.
        let script = Script::default();
        let urls = discovery(&script)
            .card_dav_urls(&address("ann@custom.example"), Some("imap.fastmail.com"))
            .unwrap();
        assert_eq!(
            urls.first().map(String::as_str),
            Some("https://carddav.fastmail.com")
        );
        assert!(urls.contains(&"https://custom.example".to_owned()));
        assert!(urls.contains(&"https://fastmail.com".to_owned()));
        // The same domain twice is only listed once.
        let urls = discovery(&script)
            .card_dav_urls(&address("ann@example.org"), Some("imap.example.org"))
            .unwrap();
        assert_eq!(
            urls.iter()
                .filter(|url| *url == "https://example.org")
                .count(),
            1
        );
    }

    #[test]
    fn other_providers_get_one_candidate_and_unknown_domains_none() {
        // A domain nothing knows: its only answering source has nothing.
        let unknown = Script::default().reply(ISPDB, Reply::Nothing);
        assert_eq!(
            discovery(&unknown)
                .discover(&address("ann@example.org"))
                .unwrap(),
            []
        );

        let script = Script::default();
        let discovery = discovery(&script);
        assert_eq!(
            discovery.discover(&address("ann@gmail.com")).unwrap(),
            [ServerSettings::Gmail(GmailSettings::default())]
        );
        let yahoo = discovery.discover(&address("ann@yahoo.com")).unwrap();
        assert_eq!(yahoo.len(), 1);
        assert_eq!(
            yahoo.first().map(ServerSettings::auth),
            Some(Auth::OAuth2(OAuthProvider::Yahoo))
        );
    }
}
