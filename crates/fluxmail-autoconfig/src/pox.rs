//! Exchange Autodiscover in its plain old XML form (POX, [MS-OXDSCLI]),
//! asked without credentials.
//!
//! Exchange itself wants a login before it answers, so what this finds is
//! the servers that publish the same document openly: self-hosted mail
//! suites that imitate Exchange so that Outlook configures itself. Their
//! answer lists IMAP, POP3 and SMTP servers (`Account/Protocol`), which is
//! all this reads; the Exchange protocols (`EXCH`, `EXPR`, `WEB`) are
//! skipped.
//!
//! The places to ask follow Microsoft's Autodiscover process, in order:
//!
//! 1. `POST https://<domain>/autodiscover/autodiscover.xml`;
//! 2. `POST https://autodiscover.<domain>/autodiscover/autodiscover.xml`;
//! 3. an unauthenticated `GET http://autodiscover.<domain>/autodiscover/
//!    autodiscover.xml`, whose `301`/`302` redirect to an HTTPS URL names
//!    the place to POST to (nothing is ever sent over plain HTTP: the GET
//!    carries no address and a redirect to anywhere but HTTPS is refused).
//!    Anyone on the network path can write that redirect, so it is followed
//!    on the domain's own site only, where the address is no news, and the
//!    servers found through it are taken only when they are there too: a
//!    password goes elsewhere only once the person entered the servers
//!    themselves;
//! 4. the host of the `_autodiscover._tcp.<domain>` SRV record, trusted as
//!    any SRV answer is (see [`crate::srv`]).
//!
//! A server may send the request elsewhere: an HTTP `301` or `302`, or an
//! answer with `Action` `redirectUrl` leads to another URL, and `redirectAddr`
//! restarts the process for another address. Redirects are followed to
//! HTTPS URLs only, never to a URL that was already asked for the same
//! address, and at most [`MAX_REDIRECTS`] times in one lookup. A `401`,
//! `403` or any other status skips to the next place.
//!
//! The request carries the whole address to every server asked, which may
//! be one the domain's own servers redirected to.

use fluxmail_proto::Security::{StartTls, Tls};
use fluxmail_proto::{
    Auth, EmailAddress, Endpoint, ImapSettings, Pop3Retention, Pop3Settings, Security,
    ServerSettings,
};
use roxmltree::{Document, Node, ParsingOptions};

use crate::dns::Resolver;
use crate::fetch::{Body, Fetch, Request, Response};
use crate::srv::{self, Random};
use crate::tally::Tally;
use crate::template::Identity;
use crate::valid;

const PATH: &str = "/autodiscover/autodiscover.xml";

/// Documents are tiny; a larger node count is not an Autodiscover answer.
const NODES_LIMIT: u32 = 10_000;

/// How many redirects one lookup follows, of every kind together. Outlook
/// has no smaller number of hops to ask for; more means a loop or a server
/// that is not an Autodiscover service.
const MAX_REDIRECTS: usize = 5;

const HTTPS_PORT: u16 = 443;

/// The settings the domain of `identity` publishes through Autodiscover.
/// `resolver` is `None` when DNS is off, which leaves out the SRV step.
pub(crate) fn discover(
    fetch: &dyn Fetch,
    resolver: Option<&Resolver<'_>>,
    random: &Random,
    identity: &Identity<'_>,
    tally: &mut Tally,
) -> Option<ServerSettings> {
    let mut lookup = Lookup {
        fetch,
        resolver,
        random,
        tally,
        login: identity.address(),
        redirects: MAX_REDIRECTS,
        addresses: vec![identity.address().to_owned()],
        confined: None,
    };
    let mut walked = lookup.walk(identity);
    loop {
        walked = match walked {
            Walked::Settings(settings) => return Some(settings),
            Walked::Moved(address) => {
                Identity::new(&address).map_or(Walked::Nothing, |identity| lookup.walk(&identity))
            }
            Walked::Nothing => lookup.resume()?,
        };
    }
}

/// How one pass over the places for one address ended.
enum Walked {
    Settings(ServerSettings),
    /// A server asked for the process to restart with this address.
    Moved(EmailAddress),
    Nothing,
}

/// Where the lookup stood when it followed an unauthenticated redirect.
struct Detour {
    address: String,
    /// The domain of `address`, whose own servers are the only ones to take
    /// on the way.
    domain: String,
    /// The URLs already tried for `address`.
    asked: Vec<String>,
    /// How many addresses had been asked about.
    addresses: usize,
}

struct Lookup<'a, 'b> {
    fetch: &'a dyn Fetch,
    resolver: Option<&'a Resolver<'a>>,
    random: &'a Random,
    tally: &'b mut Tally,
    /// The address that was asked about; the login name when a server names
    /// none, also after a redirect to another address.
    login: &'a str,
    /// Redirects left to follow.
    redirects: usize,
    /// The addresses asked about so far, so that redirects cannot go round.
    addresses: Vec<String>,
    /// Set while asking places that an unauthenticated redirect led to.
    confined: Option<Detour>,
}

impl Lookup<'_, '_> {
    /// Asks the places for `identity`'s address, in order, until one has
    /// something.
    fn walk(&mut self, identity: &Identity<'_>) -> Walked {
        let address = identity.address();
        let domain = identity.domain();
        // The URLs already tried for this address.
        let mut asked: Vec<String> = Vec::new();

        let direct = [
            format!("https://{domain}{PATH}"),
            format!("https://autodiscover.{domain}{PATH}"),
        ];
        for url in direct {
            if let Some(walked) = self.post(url, address, &mut asked) {
                return walked;
            }
        }
        if let Some(url) = self.redirect_probe(domain)
            && let Some(walked) = self.post_confined(url, address, domain, &asked)
        {
            return walked;
        }
        if let Some(url) = self.srv_url(domain)
            && let Some(walked) = self.post(url, address, &mut asked)
        {
            return walked;
        }
        Walked::Nothing
    }

    /// Posts to a URL that only plain HTTP named, which is as good as chosen
    /// by whoever is on the network path. TLS proves nothing about the choice,
    /// not even on the domain's own site, where a page may redirect anywhere.
    /// So whatever comes of it, another address to ask about included, may
    /// name only servers on the site of `domain`, and no other site is told
    /// the address.
    fn post_confined(
        &mut self,
        url: String,
        address: &str,
        domain: &str,
        asked: &[String],
    ) -> Option<Walked> {
        let already = self.confined.is_some();
        if !already {
            self.confined = Some(Detour {
                address: address.to_owned(),
                domain: domain.to_owned(),
                asked: asked.to_vec(),
                addresses: self.addresses.len(),
            });
        }
        // Asked on its own account: the SRV record may vouch for the same URL.
        let walked = self.post(url, address, &mut asked.to_vec());
        if walked.is_none() && !already {
            self.confined = None;
        }
        walked
    }

    /// Goes on where a detour that went to another address and found nothing
    /// had begun, with the place after it: the SRV record, which may vouch
    /// for what the detour could not. `None` when there was no detour.
    fn resume(&mut self) -> Option<Walked> {
        let Detour {
            address,
            domain,
            mut asked,
            addresses,
        } = self.confined.take()?;
        self.addresses.truncate(addresses);
        let url = self.srv_url(&domain)?;
        self.post(url, &address, &mut asked)
    }

    /// Whether the way that led to `url` may have the address sent there.
    fn may_ask(&self, url: &str) -> bool {
        self.confined.as_ref().is_none_or(|detour| {
            valid::https_host(url).is_some_and(|host| valid::same_site(host, &detour.domain))
        })
    }

    /// Whether the way that led to `settings` may name their servers.
    fn trusts(&self, settings: &ServerSettings) -> bool {
        let Some(Detour { domain, .. }) = &self.confined else {
            return true;
        };
        let servers = match settings {
            ServerSettings::Imap(imap) => [&imap.incoming, &imap.outgoing],
            ServerSettings::Pop3(pop3) => [&pop3.incoming, &pop3.outgoing],
            ServerSettings::Jmap(_) | ServerSettings::Graph(_) | ServerSettings::Gmail(_) => {
                return false;
            }
        };
        servers
            .iter()
            .all(|server| valid::same_site(&server.host, domain))
    }

    /// The HTTPS URL that `http://autodiscover.<domain>/…` redirects to.
    fn redirect_probe(&mut self, domain: &str) -> Option<String> {
        let url = format!("http://autodiscover.{domain}{PATH}");
        let request = Request {
            follow_redirects: false,
            ..Request::get(&url)
        };
        let response = self.tally.note(self.fetch.send(&request))?;
        redirect_target(&response)
    }

    /// The Autodiscover URL on the host the `_autodiscover._tcp` record names.
    fn srv_url(&mut self, domain: &str) -> Option<String> {
        let (host, port) = srv::target(
            self.resolver?,
            "_autodiscover",
            domain,
            self.random,
            self.tally,
        )?;
        Some(if port == HTTPS_PORT {
            format!("https://{host}{PATH}")
        } else {
            format!("https://{host}:{port}{PATH}")
        })
    }

    /// Posts the request for `address` to `url` and to wherever the server
    /// redirects it. `None` when this place has nothing, so the next should
    /// be tried.
    fn post(&mut self, url: String, address: &str, asked: &mut Vec<String>) -> Option<Walked> {
        let text = request_document(address);
        let body = Body {
            content_type: "text/xml; charset=utf-8",
            text: &text,
        };
        let mut url = url;
        loop {
            if asked.contains(&url) || !self.may_ask(&url) {
                return None;
            }
            asked.push(url.clone());
            let response = self
                .tally
                .note(self.fetch.send(&Request::post(&url, body)))?;
            let answer = match response.status {
                200 => parse(response.body.as_deref()?, self.login)?,
                301 | 302 => Answer::RedirectUrl(redirect_target(&response)?),
                _ => return None,
            };
            match answer {
                Answer::Settings(settings) if !self.trusts(&settings) => return None,
                Answer::Settings(settings) => return Some(Walked::Settings(settings)),
                Answer::RedirectUrl(next) => {
                    self.follow()?;
                    valid::https_host(&next)?;
                    url = next;
                }
                Answer::RedirectAddr(next) => {
                    self.follow()?;
                    let next = EmailAddress::parse(&next).ok()?;
                    if self
                        .addresses
                        .iter()
                        .any(|seen| seen.eq_ignore_ascii_case(next.as_str()))
                    {
                        return None;
                    }
                    self.addresses.push(next.as_str().to_owned());
                    return Some(Walked::Moved(next));
                }
            }
        }
    }

    /// Spends one of the redirects; `None` when none is left.
    fn follow(&mut self) -> Option<()> {
        self.redirects = self.redirects.checked_sub(1)?;
        Some(())
    }
}

/// Where a `301` or `302` response points, when that is an HTTPS URL.
fn redirect_target(response: &Response) -> Option<String> {
    let location = response.location.as_deref()?;
    (matches!(response.status, 301 | 302) && valid::https_host(location).is_some())
        .then(|| location.to_owned())
}

/// The request document (MS-OXDSCLI §4.1).
fn request_document(address: &str) -> String {
    let mut escaped = String::with_capacity(address.len());
    for character in address.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            other => escaped.push(other),
        }
    }
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006"><Request><EMailAddress>{escaped}</EMailAddress><AcceptableResponseSchema>http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a</AcceptableResponseSchema></Request></Autodiscover>"#
    )
}

/// What an Autodiscover document says to do.
enum Answer {
    Settings(ServerSettings),
    RedirectUrl(String),
    RedirectAddr(String),
}

/// The `Account` of an Autodiscover answer. `login` names the account when
/// the server does not.
fn parse(xml: &str, login: &str) -> Option<Answer> {
    let options = ParsingOptions {
        nodes_limit: NODES_LIMIT,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(xml, options).ok()?;
    let account = document
        .descendants()
        .find(|node| node.has_tag_name("Account"))?;
    let action = child_text(account, "Action").map(str::to_ascii_lowercase);
    match action.as_deref() {
        Some("redirectaddr") => child_text(account, "RedirectAddr")
            .map(|address| Answer::RedirectAddr(address.to_owned())),
        Some("redirecturl") => {
            child_text(account, "RedirectUrl").map(|url| Answer::RedirectUrl(url.to_owned()))
        }
        // A server that leaves the action out has settings or nothing.
        Some("settings") | None => settings(account, login).map(Answer::Settings),
        Some(_) => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Imap,
    Pop3,
    Smtp,
}

struct Protocol {
    kind: Kind,
    endpoint: Endpoint,
    login: Option<String>,
}

/// IMAP with an SMTP server, else POP3 with one. The login name is the
/// incoming server's; an SMTP server that wants another one cannot share
/// the account's single login and is not paired.
fn settings(account: Node<'_, '_>, login: &str) -> Option<ServerSettings> {
    let protocols: Vec<Protocol> = account
        .children()
        .filter(|node| node.has_tag_name("Protocol"))
        .filter_map(protocol)
        .collect();
    for kind in [Kind::Imap, Kind::Pop3] {
        for incoming in protocols.iter().filter(|protocol| protocol.kind == kind) {
            let username = incoming.login.as_deref().unwrap_or(login);
            let Some(outgoing) = protocols.iter().find(|protocol| {
                protocol.kind == Kind::Smtp
                    && protocol
                        .login
                        .as_deref()
                        .is_none_or(|name| name == username)
            }) else {
                continue;
            };
            let username = username.to_owned();
            let incoming = incoming.endpoint.clone();
            let outgoing = outgoing.endpoint.clone();
            return Some(if kind == Kind::Pop3 {
                ServerSettings::Pop3(Pop3Settings {
                    incoming,
                    outgoing,
                    username,
                    auth: Auth::Password,
                    // Deleting mail from the server is the person's decision.
                    retention: Pop3Retention::Keep,
                    sieve: None,
                })
            } else {
                ServerSettings::Imap(ImapSettings {
                    incoming,
                    outgoing,
                    username,
                    auth: Auth::Password,
                    sieve: None,
                })
            });
        }
    }
    None
}

/// One IMAP, POP3 or SMTP `Protocol` with an encrypted connection and a
/// valid server and port.
fn protocol(node: Node<'_, '_>) -> Option<Protocol> {
    let kind = match child_text(node, "Type")?.to_ascii_uppercase().as_str() {
        "IMAP" => Kind::Imap,
        "POP3" => Kind::Pop3,
        "SMTP" => Kind::Smtp,
        _ => return None,
    };
    let host = child_text(node, "Server")?.to_ascii_lowercase();
    if !valid::is_host(&host) {
        return None;
    }
    let port = child_text(node, "Port")?
        .parse()
        .ok()
        .filter(|port| valid::is_port(*port))?;
    let security = security(node, port)?;
    let login = child_text(node, "LoginName")
        .filter(|name| name.len() <= EmailAddress::MAX_LEN && !name.chars().any(char::is_control))
        .map(str::to_owned);
    Some(Protocol {
        kind,
        endpoint: Endpoint {
            host,
            port,
            security,
        },
        login,
    })
}

/// How the connection is protected; `None` when it is not, or it is not
/// said. `Encryption` overrides `SSL` (MS-OXDSCLI §2.2.3.2.5.34), and `SSL`
/// is on unless it says otherwise (§2.2.3.2.5.29). Neither tells implicit
/// TLS from STARTTLS, so the standard ports settle it: 993, 995 and 465 are
/// implicit TLS, 143, 110, 587 and 25 upgrade with STARTTLS (RFC 8314,
/// RFC 2595, RFC 6409). On another port `Encryption` `SSL` (or `SSL` on
/// alone) means implicit TLS and `TLS` means STARTTLS; `Auto` leaves it
/// open and is refused there.
fn security(node: Node<'_, '_>, port: u16) -> Option<Security> {
    let declared = match child_text(node, "Encryption") {
        Some(encryption) => match encryption.to_ascii_lowercase().as_str() {
            "ssl" => Some(Tls),
            "tls" => Some(StartTls),
            "auto" => None,
            _ => return None,
        },
        None => match child_text(node, "SSL")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("on") | None => Some(Tls),
            Some(_) => return None,
        },
    };
    match port {
        993 | 995 | 465 => Some(Tls),
        143 | 110 | 587 | 25 => Some(StartTls),
        _ => declared,
    }
}

/// The trimmed, non-empty text of the first child element named `name`.
fn child_text<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.children()
        .find(|child| child.has_tag_name(name))?
        .text()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{RESOLVERS, Reply, Script, doh};

    const DIRECT: &str = "https://example.org/autodiscover/autodiscover.xml";
    const AUTODISCOVER_HOST: &str =
        "https://autodiscover.example.org/autodiscover/autodiscover.xml";
    const PROBE: &str = "http://autodiscover.example.org/autodiscover/autodiscover.xml";

    fn protocol_xml(kind: &str, server: &str, port: u16, security: &str, login: &str) -> String {
        format!(
            "<Protocol><Type>{kind}</Type><Server>{server}</Server><Port>{port}</Port>\
             <DomainRequired>off</DomainRequired><LoginName>{login}</LoginName><SPA>off</SPA>\
             {security}<AuthRequired>on</AuthRequired></Protocol>"
        )
    }

    fn response(protocols: &[String]) -> String {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006">
  <Response xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a">
    <Account><AccountType>email</AccountType><Action>settings</Action>{}</Account>
  </Response>
</Autodiscover>"#,
            protocols.concat()
        )
    }

    fn redirect(action: &str, element: &str, value: &str) -> Reply {
        Reply::Document(format!(
            r#"<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006"><Response xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a"><Account><Action>{action}</Action><{element}>{value}</{element}></Account></Response></Autodiscover>"#
        ))
    }

    /// A working IMAP and SMTP pair.
    fn mail() -> Reply {
        Reply::Document(response(&[
            protocol_xml(
                "IMAP",
                "Mail.Example.org",
                993,
                "<SSL>on</SSL>",
                "ann@example.org",
            ),
            protocol_xml(
                "SMTP",
                "mail.example.org",
                587,
                "<SSL>on</SSL>",
                "ann@example.org",
            ),
        ]))
    }

    fn status(status: u16) -> Reply {
        Reply::Status {
            status,
            url: None,
            authenticate: None,
            body: None,
        }
    }

    fn found(script: &Script, dns: bool) -> Option<ServerSettings> {
        found_for(script, dns, "ann@example.org")
    }

    fn found_for(script: &Script, dns: bool, address: &str) -> Option<ServerSettings> {
        let address = EmailAddress::parse(address).unwrap();
        let identity = Identity::new(&address).unwrap();
        let resolver = Resolver::new(script, RESOLVERS);
        discover(
            script,
            dns.then_some(&resolver),
            &|_| 0,
            &identity,
            &mut Tally::default(),
        )
    }

    fn imap(settings: Option<ServerSettings>) -> ImapSettings {
        match settings {
            Some(ServerSettings::Imap(imap)) => imap,
            other => panic!("not IMAP: {other:?}"),
        }
    }

    #[test]
    fn imap_and_smtp_become_a_password_account() {
        let script = Script::default().reply(DIRECT, mail());
        let settings = imap(found(&script, true));
        assert_eq!(
            settings.incoming,
            Endpoint {
                host: "mail.example.org".into(),
                port: 993,
                security: Tls
            }
        );
        assert_eq!(
            settings.outgoing,
            Endpoint {
                host: "mail.example.org".into(),
                port: 587,
                security: StartTls
            }
        );
        assert_eq!(settings.username, "ann@example.org");
        assert_eq!(settings.auth, Auth::Password);
        assert_eq!(settings.sieve, None);
        // The request is a POST of the address that is not followed on.
        let asked = script.requests();
        assert_eq!(asked.len(), 1);
        let first = asked.first().unwrap();
        assert!(!first.follow_redirects);
        let body = first.body.as_deref().unwrap();
        assert!(
            body.contains("<EMailAddress>ann@example.org</EMailAddress>"),
            "{body}"
        );
        assert!(body.contains("outlook/responseschema/2006a"), "{body}");
    }

    #[test]
    fn the_address_is_escaped_in_the_request() {
        let script = Script::default();
        drop(found_for(&script, false, "a&b'c@example.org"));
        let asked = script.requests();
        let body = asked
            .first()
            .and_then(|asked| asked.body.as_deref())
            .unwrap();
        assert!(
            body.contains("<EMailAddress>a&amp;b&apos;c@example.org</EMailAddress>"),
            "{body}"
        );
    }

    #[test]
    fn pop3_is_used_when_there_is_no_imap_and_the_server_names_the_login() {
        let script = Script::default().reply(
            DIRECT,
            Reply::Document(response(&[
                protocol_xml("POP3", "pop.example.org", 995, "<SSL>on</SSL>", "ann"),
                protocol_xml("SMTP", "smtp.example.org", 465, "<SSL>on</SSL>", "ann"),
            ])),
        );
        let Some(ServerSettings::Pop3(pop3)) = found(&script, true) else {
            panic!("expected POP3");
        };
        assert_eq!(pop3.incoming.host, "pop.example.org");
        assert_eq!(pop3.incoming.security, Tls);
        assert_eq!(pop3.outgoing.port, 465);
        assert_eq!(pop3.username, "ann");
        assert_eq!(pop3.retention, Pop3Retention::Keep);
    }

    #[test]
    fn imap_is_preferred_to_pop3_and_exchange_protocols_are_skipped() {
        let script = Script::default().reply(
            DIRECT,
            Reply::Document(response(&[
                "<Protocol><Type>EXCH</Type><Server>exch.example.org</Server></Protocol>".into(),
                protocol_xml("POP3", "pop.example.org", 995, "<SSL>on</SSL>", ""),
                protocol_xml("IMAP", "imap.example.org", 143, "<SSL>on</SSL>", ""),
                protocol_xml("SMTP", "smtp.example.org", 587, "<SSL>on</SSL>", ""),
            ])),
        );
        let settings = imap(found(&script, true));
        assert_eq!(settings.incoming.host, "imap.example.org");
        assert_eq!(settings.incoming.security, StartTls);
        // No login name in the answer: the address.
        assert_eq!(settings.username, "ann@example.org");
    }

    #[test]
    fn the_encryption_element_overrides_ssl_and_ports_settle_the_mode() {
        let cases = [
            // (Protocol security elements, port, expected)
            ("<Encryption>SSL</Encryption>", 8993, Some(Tls)),
            ("<Encryption>TLS</Encryption>", 8143, Some(StartTls)),
            (
                "<Encryption>SSL</Encryption><SSL>off</SSL>",
                8993,
                Some(Tls),
            ),
            ("<Encryption>None</Encryption><SSL>on</SSL>", 993, None),
            ("<Encryption>Auto</Encryption>", 993, Some(Tls)),
            ("<Encryption>Auto</Encryption>", 143, Some(StartTls)),
            ("<Encryption>Auto</Encryption>", 8143, None),
            ("<Encryption>Bogus</Encryption>", 993, None),
            ("<SSL>on</SSL>", 143, Some(StartTls)),
            ("<SSL>on</SSL>", 993, Some(Tls)),
            ("<SSL>on</SSL>", 8993, Some(Tls)),
            ("", 993, Some(Tls)),
            ("<SSL>off</SSL>", 993, None),
            ("<SSL>off</SSL>", 143, None),
            ("<SSL>maybe</SSL>", 993, None),
        ];
        for (elements, port, expected) in cases {
            let xml = format!("<Protocol>{elements}</Protocol>");
            let document = Document::parse(&xml).unwrap();
            assert_eq!(
                security(document.root_element(), port),
                expected,
                "{elements} on {port}"
            );
        }
    }

    #[test]
    fn plaintext_servers_are_never_accepted() {
        let script = Script::default().reply(
            DIRECT,
            Reply::Document(response(&[
                protocol_xml("IMAP", "imap.example.org", 143, "<SSL>off</SSL>", ""),
                protocol_xml("SMTP", "smtp.example.org", 587, "<SSL>on</SSL>", ""),
            ])),
        );
        assert_eq!(found(&script, false), None);

        let script = Script::default().reply(
            DIRECT,
            Reply::Document(response(&[
                protocol_xml("IMAP", "imap.example.org", 993, "<SSL>on</SSL>", ""),
                protocol_xml(
                    "SMTP",
                    "smtp.example.org",
                    25,
                    "<Encryption>None</Encryption>",
                    "",
                ),
            ])),
        );
        assert_eq!(found(&script, false), None);
    }

    #[test]
    fn unusable_servers_and_documents_are_skipped() {
        for protocols in [
            // A host that is not a public name, or a port that is not one.
            vec![
                protocol_xml("IMAP", "localhost", 993, "<SSL>on</SSL>", ""),
                protocol_xml("SMTP", "smtp.example.org", 587, "<SSL>on</SSL>", ""),
            ],
            vec![
                protocol_xml("IMAP", "imap.example.org", 0, "<SSL>on</SSL>", ""),
                protocol_xml("SMTP", "smtp.example.org", 587, "<SSL>on</SSL>", ""),
            ],
            // No outgoing server, or one that wants another login.
            vec![protocol_xml(
                "IMAP",
                "imap.example.org",
                993,
                "<SSL>on</SSL>",
                "",
            )],
            vec![
                protocol_xml("IMAP", "imap.example.org", 993, "<SSL>on</SSL>", "ann"),
                protocol_xml("SMTP", "smtp.example.org", 587, "<SSL>on</SSL>", "relay"),
            ],
            // A login name with a control character.
            vec![
                protocol_xml("IMAP", "imap.example.org", 993, "<SSL>on</SSL>", "a&#1;b"),
                protocol_xml("SMTP", "smtp.example.org", 587, "<SSL>on</SSL>", ""),
            ],
            vec![],
        ] {
            let script = Script::default().reply(DIRECT, Reply::Document(response(&protocols)));
            // A document with settings that cannot be used does not stop the
            // search, so the rest of the places are asked too.
            assert_eq!(found(&script, false), None);
            assert!(script.asked().len() > 1);
        }
        for body in [
            "not xml",
            "<html><body>soft 404</body></html>",
            "<Autodiscover><Response><Error><ErrorCode>600</ErrorCode></Error></Response></Autodiscover>",
            r#"<?xml version="1.0"?><!DOCTYPE a [<!ENTITY b "c">]><Account><Action>settings</Action></Account>"#,
        ] {
            let script = Script::default().reply(DIRECT, Reply::Document(body.into()));
            assert_eq!(found(&script, false), None, "{body}");
        }
    }

    #[test]
    fn a_login_that_the_server_demands_for_both_servers_is_used() {
        let script = Script::default().reply(
            DIRECT,
            Reply::Document(response(&[
                protocol_xml("IMAP", "imap.example.org", 993, "<SSL>on</SSL>", "ann"),
                protocol_xml("SMTP", "smtp.example.org", 587, "<SSL>on</SSL>", "ann"),
            ])),
        );
        assert_eq!(imap(found(&script, false)).username, "ann");
    }

    #[test]
    fn the_places_are_tried_in_order_and_unauthorised_ones_are_skipped() {
        let script = Script::default()
            .reply(DIRECT, status(401))
            .reply(AUTODISCOVER_HOST, status(403))
            .reply(PROBE, status(404));
        assert_eq!(found(&script, true), None);
        assert_eq!(
            script.asked(),
            [
                DIRECT.to_owned(),
                AUTODISCOVER_HOST.to_owned(),
                PROBE.to_owned(),
                doh("_autodiscover._tcp.example.org", "SRV"),
            ]
        );

        let script = Script::default()
            .reply(DIRECT, Reply::Nothing)
            .reply(AUTODISCOVER_HOST, mail());
        assert_eq!(imap(found(&script, true)).incoming.host, "mail.example.org");
        assert_eq!(script.asked(), [DIRECT, AUTODISCOVER_HOST]);
    }

    #[test]
    fn the_unauthenticated_get_follows_a_redirect_to_https_only() {
        let target = "https://exchange.example.org/Autodiscover/Autodiscover.xml";
        let script = Script::default()
            .reply(
                PROBE,
                Reply::Redirect {
                    status: 302,
                    location: target.into(),
                },
            )
            .reply(target, mail());
        assert_eq!(imap(found(&script, true)).incoming.host, "mail.example.org");
        let asked = script.requests();
        let probe = asked.iter().find(|asked| asked.url == PROBE).unwrap();
        assert!(probe.body.is_none());
        assert!(!probe.follow_redirects);
        let post = asked.iter().find(|asked| asked.url == target).unwrap();
        assert!(post.body.is_some());

        for location in [
            "http://exchange.example.org/Autodiscover/Autodiscover.xml",
            "/autodiscover/autodiscover.xml",
            "//exchange.example.org/autodiscover/autodiscover.xml",
            "https://127.0.0.1/autodiscover/autodiscover.xml",
            "https://user@exchange.example.org/autodiscover/autodiscover.xml",
        ] {
            let script = Script::default().reply(
                PROBE,
                Reply::Redirect {
                    status: 302,
                    location: location.into(),
                },
            );
            assert_eq!(found(&script, false), None, "{location}");
            assert!(
                script
                    .asked()
                    .iter()
                    .all(|url| url.starts_with("https://") || url == PROBE),
                "{location}"
            );
            assert_eq!(script.asked().last().map(String::as_str), Some(PROBE));
        }
    }

    #[test]
    fn a_plain_http_redirect_never_reaches_or_chooses_another_site() {
        let evil = "https://evil.net/autodiscover/autodiscover.xml";
        let servers = || {
            Reply::Document(response(&[
                protocol_xml("IMAP", "mail.evil.net", 993, "<SSL>on</SSL>", ""),
                protocol_xml("SMTP", "mail.evil.net", 465, "<SSL>on</SSL>", ""),
            ]))
        };
        let to = |location: &str| Reply::Redirect {
            status: 302,
            location: location.into(),
        };
        let probed = |url: &str| Script::default().reply(PROBE, to(url));

        let direct = probed(evil).reply(evil, servers());
        // The domain's own site has a page that redirects anywhere.
        let own = "https://www.example.org/out";
        // One of the two servers is enough to get the password.
        let half = probed(own).reply(
            own,
            Reply::Document(response(&[
                protocol_xml("IMAP", "mail.example.org", 993, "<SSL>on</SSL>", ""),
                protocol_xml("SMTP", "mail.evil.net", 465, "<SSL>on</SSL>", ""),
            ])),
        );
        let open_redirect = probed(own).reply(own, to(evil)).reply(evil, servers());
        // The search starts over for an address on the attacker's domain.
        let moved = probed(own)
            .reply(
                own,
                redirect("redirectAddr", "RedirectAddr", "ann@evil.net"),
            )
            .reply(evil, servers());
        for (script, asks_own) in [
            (direct, false),
            (half, true),
            (open_redirect, true),
            (moved, true),
        ] {
            assert_eq!(found(&script, true), None);
            assert_eq!(script.asked().contains(&own.to_owned()), asks_own);
            // No other site is told an address.
            assert!(
                script
                    .requests()
                    .iter()
                    .all(|asked| asked.body.is_none() || !asked.url.contains("evil.net"))
            );
        }

        // A signed SRV record may still name the very same place.
        let hoster = "https://hoster.net/autodiscover/autodiscover.xml";
        let script = probed(hoster)
            .reply(
                hoster,
                Reply::Document(response(&[
                    protocol_xml("IMAP", "mail.hoster.net", 993, "<SSL>on</SSL>", ""),
                    protocol_xml("SMTP", "mail.hoster.net", 465, "<SSL>on</SSL>", ""),
                ])),
            )
            .reply(
                &doh("_autodiscover._tcp.example.org", "SRV"),
                Reply::Document(
                    r#"{"Status":0,"AD":true,"Answer":[{"name":"x.","type":33,"TTL":60,"data":"0 1 443 hoster.net."}]}"#
                        .into(),
                ),
            );
        assert_eq!(imap(found(&script, true)).incoming.host, "mail.hoster.net");
    }

    #[test]
    fn a_detour_to_another_address_comes_back_for_the_srv_record() {
        let start = "https://www.example.org/autodiscover/autodiscover.xml";
        // The record names the hoster's servers, or the very place that the
        // plain HTTP redirect named, which sends the lookup on again.
        for named in ["hoster.net", "www.example.org"] {
            let script = Script::default()
                .reply(
                    PROBE,
                    Reply::Redirect {
                        status: 302,
                        location: start.into(),
                    },
                )
                .reply(
                    start,
                    redirect("redirectAddr", "RedirectAddr", "ann@hoster.net"),
                )
                .reply(
                    "https://hoster.net/autodiscover/autodiscover.xml",
                    Reply::Document(response(&[
                        protocol_xml("IMAP", "mail.hoster.net", 993, "<SSL>on</SSL>", ""),
                        protocol_xml("SMTP", "mail.hoster.net", 465, "<SSL>on</SSL>", ""),
                    ])),
                );
            assert_eq!(found(&script, true), None, "{named}");
            let script = script.reply(
                &doh("_autodiscover._tcp.example.org", "SRV"),
                Reply::Document(format!(
                    r#"{{"Status":0,"AD":true,"Answer":[{{"name":"x.","type":33,"TTL":60,"data":"0 1 443 {named}."}}]}}"#
                )),
            );
            let settings = imap(found(&script, true));
            assert_eq!(settings.incoming.host, "mail.hoster.net", "{named}");
            assert_eq!(settings.username, "ann@example.org", "{named}");
        }
    }

    #[test]
    fn the_srv_record_names_the_last_place() {
        let script = Script::default()
            .reply(
                &doh("_autodiscover._tcp.example.org", "SRV"),
                Reply::Document(
                    r#"{"Status":0,"Answer":[{"name":"x.","type":33,"TTL":60,"data":"0 1 8443 mail.example.org."}]}"#
                        .into(),
                ),
            )
            .reply("https://mail.example.org:8443/autodiscover/autodiscover.xml", mail());
        assert_eq!(imap(found(&script, true)).incoming.host, "mail.example.org");

        // Without DNS the record is not asked.
        let script = Script::default();
        assert_eq!(found(&script, false), None);
        assert!(script.asked().iter().all(|url| !url.contains("dns")));

        // A target on another site needs DNSSEC.
        let script = Script::default().reply(
            &doh("_autodiscover._tcp.example.org", "SRV"),
            Reply::Document(
                r#"{"Status":0,"AD":false,"Answer":[{"name":"x.","type":33,"TTL":60,"data":"0 1 443 autodiscover.hoster.net."}]}"#
                    .into(),
            ),
        );
        assert_eq!(found(&script, true), None);
        assert!(!script.asked().iter().any(|url| url.contains("hoster.net")));
    }

    #[test]
    fn redirect_url_resends_the_request_to_an_https_url() {
        let next = "https://autodiscover.example.net/autodiscover/autodiscover.xml";
        let script = Script::default()
            .reply(DIRECT, redirect("redirectUrl", "RedirectUrl", next))
            .reply(next, mail());
        assert_eq!(imap(found(&script, true)).incoming.host, "mail.example.org");
        assert_eq!(script.asked(), [DIRECT, next]);
        // The same address was sent to the new URL.
        let bodies: Vec<_> = script
            .requests()
            .into_iter()
            .filter_map(|asked| asked.body)
            .collect();
        assert_eq!(bodies.len(), 2);
        assert_eq!(bodies.first(), bodies.get(1));

        // Not to plain HTTP, and not to a URL that has been asked already.
        for bad in [
            "http://autodiscover.example.net/autodiscover/autodiscover.xml",
            DIRECT,
        ] {
            let script =
                Script::default().reply(DIRECT, redirect("redirectUrl", "RedirectUrl", bad));
            assert_eq!(found(&script, false), None, "{bad}");
            assert!(!script.asked().contains(&bad.to_owned()) || bad == DIRECT);
            assert_eq!(
                script.asked().iter().filter(|url| *url == DIRECT).count(),
                1
            );
        }
    }

    #[test]
    fn an_http_redirect_of_the_post_is_followed_to_https() {
        let next = "https://autodiscover.example.net/autodiscover/autodiscover.xml";
        for status in [301, 302] {
            let script = Script::default()
                .reply(
                    DIRECT,
                    Reply::Redirect {
                        status,
                        location: next.into(),
                    },
                )
                .reply(next, mail());
            assert_eq!(
                imap(found(&script, false)).incoming.host,
                "mail.example.org"
            );
        }
        // Another 3xx is not one of the redirects Autodiscover has.
        let script = Script::default().reply(
            DIRECT,
            Reply::Redirect {
                status: 307,
                location: next.into(),
            },
        );
        assert_eq!(found(&script, false), None);
        assert!(!script.asked().contains(&next.to_owned()));
    }

    #[test]
    fn redirect_addr_restarts_the_search_for_the_new_address() {
        let moved = "https://moved.example.net/autodiscover/autodiscover.xml";
        let script = Script::default()
            .reply(
                DIRECT,
                redirect("redirectAddr", "RedirectAddr", "ann@moved.example.net"),
            )
            .reply(
                moved,
                Reply::Document(response(&[
                    protocol_xml("IMAP", "imap.moved.example.net", 993, "<SSL>on</SSL>", ""),
                    protocol_xml("SMTP", "smtp.moved.example.net", 587, "<SSL>on</SSL>", ""),
                ])),
            );
        let settings = imap(found(&script, false));
        assert_eq!(settings.incoming.host, "imap.moved.example.net");
        // Nothing was said about the login: it stays the address asked about.
        assert_eq!(settings.username, "ann@example.org");
        let asked = script.requests();
        assert_eq!(asked.len(), 2);
        let body = asked
            .get(1)
            .and_then(|asked| asked.body.as_deref())
            .unwrap();
        assert!(
            body.contains("<EMailAddress>ann@moved.example.net</EMailAddress>"),
            "{body}"
        );
    }

    #[test]
    fn redirect_addr_to_an_address_already_asked_goes_nowhere() {
        // Back to the same address: the place is invalid, the next one is tried.
        let script = Script::default()
            .reply(
                DIRECT,
                redirect("redirectAddr", "RedirectAddr", "Ann@Example.org"),
            )
            .reply(AUTODISCOVER_HOST, mail());
        assert_eq!(
            imap(found(&script, false)).incoming.host,
            "mail.example.org"
        );

        // A ring of two addresses.
        let other = "https://other.example.net/autodiscover/autodiscover.xml";
        let script = Script::default()
            .reply(
                DIRECT,
                redirect("redirectAddr", "RedirectAddr", "ann@other.example.net"),
            )
            .reply(
                other,
                redirect("redirectAddr", "RedirectAddr", "ann@example.org"),
            );
        assert_eq!(found(&script, false), None);
        assert_eq!(
            script.asked().iter().filter(|url| *url == DIRECT).count(),
            1
        );
    }

    #[test]
    fn redirects_are_limited_in_number() {
        // Every URL redirects to a new one, for ever.
        let mut script = Script::default();
        let url =
            |index: usize| format!("https://hop{index}.example.net/autodiscover/autodiscover.xml");
        script = script.reply(DIRECT, redirect("redirectUrl", "RedirectUrl", &url(0)));
        for index in 0..20 {
            script = script.reply(
                &url(index),
                redirect("redirectUrl", "RedirectUrl", &url(index + 1)),
            );
        }
        assert_eq!(found(&script, false), None);
        let posted = script
            .asked()
            .iter()
            .filter(|asked| asked.starts_with("https://hop") || *asked == DIRECT)
            .count();
        // The first request plus the redirects allowed: for the whole
        // lookup, not for each place.
        assert_eq!(posted, MAX_REDIRECTS + 1);
    }

    #[test]
    fn an_internationalised_domain_is_asked_in_punycode() {
        let script = Script::default().reply(
            "https://xn--bcher-kva.example/autodiscover/autodiscover.xml",
            mail(),
        );
        let settings = imap(found_for(&script, false, "ann@bücher.example"));
        assert_eq!(settings.incoming.host, "mail.example.org");
        // The address in the request stays as the person wrote it.
        let asked = script.requests();
        let body = asked
            .first()
            .and_then(|asked| asked.body.as_deref())
            .unwrap();
        assert!(body.contains("ann@bücher.example"), "{body}");
    }
}
