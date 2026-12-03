//! Reads a Mozilla `clientConfig` document (config-v1.1.xml).

use fluxmail_proto::{
    Auth, Endpoint, ImapSettings, OAuthProvider, Pop3Retention, Pop3Settings, Security,
    ServerSettings,
};
use roxmltree::{Document, Node, ParsingOptions};

use crate::presets::oauth_provider;
use crate::template::{Identity, expand};
use crate::valid;

/// Documents are tiny; a larger node count is not an autoconfig document.
const NODES_LIMIT: u32 = 10_000;

/// Authentication methods a stored password can satisfy.
const PASSWORD_AUTH: [&str; 4] = [
    "password-cleartext",
    "password-encrypted",
    "plain",
    "secure",
];

/// The first usable account in `xml`: IMAP with its SMTP server, else POP3
/// with its SMTP server. A server is usable when its connection is
/// encrypted, its host and port are valid, and, if it lists authentication
/// methods, one of them is OAuth 2.0 with a provider FluxMail knows or
/// takes a password. A pair shares one sign-in: OAuth 2.0 when both servers
/// offer it and the provider is known, else a password. The login name is
/// the incoming server's. `None` when the document is not valid XML or
/// lacks a usable pair.
pub(crate) fn parse(xml: &str, identity: &Identity<'_>) -> Option<ServerSettings> {
    let options = ParsingOptions {
        nodes_limit: NODES_LIMIT,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(xml, options).ok()?;
    let outgoing = servers(&document, "outgoingServer", "smtp", identity);
    if let Some(pair) = pair(&document, "imap", &outgoing, identity) {
        return Some(ServerSettings::Imap(ImapSettings {
            incoming: pair.incoming,
            outgoing: pair.outgoing,
            username: pair.username,
            auth: pair.auth,
            sieve: None,
        }));
    }
    let pair = pair(&document, "pop3", &outgoing, identity)?;
    Some(ServerSettings::Pop3(Pop3Settings {
        incoming: pair.incoming,
        outgoing: pair.outgoing,
        username: pair.username,
        auth: pair.auth,
        // Deleting mail from the server is the person's decision.
        retention: Pop3Retention::Keep,
        sieve: None,
    }))
}

struct Pair {
    incoming: Endpoint,
    outgoing: Endpoint,
    username: String,
    auth: Auth,
}

/// The first `protocol` server that some SMTP server can sign in with the
/// same way.
fn pair(
    document: &Document<'_>,
    protocol: &str,
    outgoing: &[Server],
    identity: &Identity<'_>,
) -> Option<Pair> {
    servers(document, "incomingServer", protocol, identity)
        .into_iter()
        .find_map(|incoming| {
            incoming.sign_ins().into_iter().find_map(|auth| {
                let smtp = outgoing.iter().find(|server| server.accepts(auth))?;
                Some(Pair {
                    incoming: incoming.endpoint.clone(),
                    outgoing: smtp.endpoint.clone(),
                    username: incoming
                        .username
                        .clone()
                        .unwrap_or_else(|| identity.address().to_owned()),
                    auth,
                })
            })
        })
}

struct Server {
    endpoint: Endpoint,
    username: Option<String>,
    password: bool,
    oauth: bool,
}

impl Server {
    /// How this server can be signed in to, best first.
    fn sign_ins(&self) -> Vec<Auth> {
        let mut auths = Vec::with_capacity(2);
        if self.oauth
            && let Some(provider) = oauth_provider(&self.endpoint.host)
        {
            auths.push(Auth::OAuth2(provider));
        }
        if self.password {
            auths.push(Auth::Password);
        }
        auths
    }

    fn accepts(&self, auth: Auth) -> bool {
        match auth {
            Auth::Password => self.password,
            Auth::OAuth2(provider) => self.oauth && self.provider() == Some(provider),
            // A published document describes a password or an OAuth sign-in,
            // never a person's own token or certificate.
            Auth::Token | Auth::ClientCertificate(_) => false,
        }
    }

    fn provider(&self) -> Option<OAuthProvider> {
        oauth_provider(&self.endpoint.host)
    }
}

/// Every usable `tag` server of `protocol`, in document order.
fn servers(
    document: &Document<'_>,
    tag: &str,
    protocol: &str,
    identity: &Identity<'_>,
) -> Vec<Server> {
    document
        .descendants()
        .filter(|node| node.has_tag_name(tag) && node.attribute("type") == Some(protocol))
        .filter_map(|node| server(node, identity))
        .collect()
}

fn server(node: Node<'_, '_>, identity: &Identity<'_>) -> Option<Server> {
    let security = match child_text(node, "socketType")?
        .to_ascii_uppercase()
        .as_str()
    {
        "SSL" => Security::Tls,
        "STARTTLS" => Security::StartTls,
        _ => return None,
    };
    let (password, oauth) = methods(node);
    if !password && !oauth {
        return None;
    }
    let host = expand(child_text(node, "hostname")?, identity).to_ascii_lowercase();
    if !valid::is_host(&host) {
        return None;
    }
    let port = child_text(node, "port")?
        .parse()
        .ok()
        .filter(|port| valid::is_port(*port))?;
    let username = child_text(node, "username").map(|template| expand(template, identity));
    Some(Server {
        endpoint: Endpoint {
            host,
            port,
            security,
        },
        username: username.filter(|name| !name.is_empty()),
        password,
        oauth,
    })
}

/// Whether the node lists a method a stored password satisfies, and
/// whether it lists OAuth 2.0. No list at all means a password.
fn methods(node: Node<'_, '_>) -> (bool, bool) {
    let mut listed = node
        .children()
        .filter(|child| child.has_tag_name("authentication"))
        .peekable();
    if listed.peek().is_none() {
        return (true, false);
    }
    let (mut password, mut oauth) = (false, false);
    for method in listed {
        let Some(text) = method.text() else { continue };
        let text = text.trim().to_ascii_lowercase();
        password |= PASSWORD_AUTH.contains(&text.as_str());
        oauth |= text == "oauth2";
    }
    (password, oauth)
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
    use fluxmail_proto::EmailAddress;

    use super::*;

    fn parse_for(xml: &str, address: &str) -> Option<ImapSettings> {
        match parse_any(xml, address)? {
            ServerSettings::Imap(imap) => Some(imap),
            other => panic!("not an IMAP account: {other:?}"),
        }
    }

    fn parse_any(xml: &str, address: &str) -> Option<ServerSettings> {
        let address = EmailAddress::parse(address).unwrap();
        parse(xml, &Identity::new(&address).unwrap())
    }

    fn document(servers: &str) -> String {
        format!(
            r#"<?xml version="1.0"?>
<clientConfig version="1.1">
  <emailProvider id="example.com">
    <domain>example.com</domain>
    {servers}
  </emailProvider>
</clientConfig>"#
        )
    }

    fn server(
        tag: &str,
        protocol: &str,
        host: &str,
        port: u16,
        socket: &str,
        auth: &str,
    ) -> String {
        format!(
            r#"<{tag} type="{protocol}">
      <hostname>{host}</hostname><port>{port}</port>
      <socketType>{socket}</socketType>
      <username>%EMAILADDRESS%</username>
      {auth}
    </{tag}>"#
        )
    }

    fn password() -> &'static str {
        "<authentication>password-cleartext</authentication>"
    }

    fn incoming(host: &str, port: u16, socket: &str, username: &str) -> String {
        format!(
            r#"<incomingServer type="imap">
      <hostname>{host}</hostname><port>{port}</port>
      <socketType>{socket}</socketType>
      <username>{username}</username>
      <authentication>password-cleartext</authentication>
    </incomingServer>"#
        )
    }

    fn outgoing(host: &str, port: u16, socket: &str) -> String {
        server("outgoingServer", "smtp", host, port, socket, password())
    }

    #[test]
    fn ssl_maps_to_tls_and_starttls_to_starttls() {
        let xml = document(&format!(
            "{}{}",
            incoming("imap.example.com", 993, "SSL", "%EMAILADDRESS%"),
            outgoing("smtp.example.com", 587, "STARTTLS"),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(
            settings.incoming,
            Endpoint {
                host: "imap.example.com".into(),
                port: 993,
                security: Security::Tls
            }
        );
        assert_eq!(
            settings.outgoing,
            Endpoint {
                host: "smtp.example.com".into(),
                port: 587,
                security: Security::StartTls
            }
        );
        assert_eq!(settings.username, "ann@example.com");
        assert_eq!(settings.auth, Auth::Password);
        assert_eq!(settings.sieve, None);
    }

    #[test]
    fn plain_servers_are_skipped_for_the_next_encrypted_one() {
        let xml = document(&format!(
            "{}{}{}{}",
            incoming("plain.example.com", 143, "plain", "%EMAILADDRESS%"),
            incoming("imap.example.com", 143, "STARTTLS", "%EMAILADDRESS%"),
            outgoing("plain.example.com", 25, "plain"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.incoming.host, "imap.example.com");
        assert_eq!(settings.incoming.security, Security::StartTls);
        assert_eq!(settings.outgoing.host, "smtp.example.com");
        assert_eq!(settings.outgoing.security, Security::Tls);
    }

    #[test]
    fn only_plain_servers_yield_nothing() {
        let xml = document(&format!(
            "{}{}",
            incoming("imap.example.com", 143, "plain", "%EMAILADDRESS%"),
            outgoing("smtp.example.com", 587, "STARTTLS"),
        ));
        assert_eq!(parse_any(&xml, "ann@example.com"), None);
    }

    #[test]
    fn username_and_host_placeholders_expand() {
        let xml = document(&format!(
            "{}{}",
            incoming("imap.%EMAILDOMAIN%", 993, "SSL", "%EMAILLOCALPART%"),
            outgoing("smtp.%EMAILDOMAIN%", 465, "SSL"),
        ));
        let settings = parse_for(&xml, "Ann.Lee@Example.COM").unwrap();
        assert_eq!(settings.incoming.host, "imap.example.com");
        assert_eq!(settings.outgoing.host, "smtp.example.com");
        assert_eq!(settings.username, "Ann.Lee");
    }

    #[test]
    fn imap_username_wins_over_smtp_username() {
        let xml = document(&format!(
            "{}{}",
            incoming("imap.example.com", 993, "SSL", "%EMAILLOCALPART%@legacy"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.username, "ann@legacy");
    }

    #[test]
    fn missing_username_falls_back_to_the_address() {
        let xml = document(
            r#"<incomingServer type="imap">
              <hostname>imap.example.com</hostname><port>993</port>
              <socketType>SSL</socketType>
            </incomingServer>
            <outgoingServer type="smtp">
              <hostname>smtp.example.com</hostname><port>465</port>
              <socketType>SSL</socketType>
            </outgoingServer>"#,
        );
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.username, "ann@example.com");
    }

    #[test]
    fn missing_smtp_yields_nothing() {
        let xml = document(&incoming("imap.example.com", 993, "SSL", "%EMAILADDRESS%"));
        assert_eq!(parse_any(&xml, "ann@example.com"), None);
    }

    #[test]
    fn pop3_is_used_when_no_imap_server_is_listed() {
        let xml = document(&format!(
            "{}{}",
            server(
                "incomingServer",
                "pop3",
                "pop.example.com",
                995,
                "SSL",
                password()
            ),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        let Some(ServerSettings::Pop3(pop3)) = parse_any(&xml, "ann@example.com") else {
            panic!("expected POP3");
        };
        assert_eq!(
            pop3.incoming,
            Endpoint {
                host: "pop.example.com".into(),
                port: 995,
                security: Security::Tls
            }
        );
        assert_eq!(pop3.outgoing.host, "smtp.example.com");
        assert_eq!(pop3.username, "ann@example.com");
        assert_eq!(pop3.auth, Auth::Password);
        assert_eq!(pop3.retention, Pop3Retention::Keep);
    }

    #[test]
    fn imap_wins_over_pop3_wherever_it_is_listed() {
        let xml = document(&format!(
            "{}{}{}",
            server(
                "incomingServer",
                "pop3",
                "pop.example.com",
                995,
                "SSL",
                password()
            ),
            incoming("imap.example.com", 993, "SSL", "%EMAILADDRESS%"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.incoming.host, "imap.example.com");
    }

    #[test]
    fn pop3_fills_in_when_the_imap_server_is_unusable() {
        let xml = document(&format!(
            "{}{}{}",
            incoming("imap.example.com", 143, "plain", "%EMAILADDRESS%"),
            server(
                "incomingServer",
                "pop3",
                "pop.example.com",
                110,
                "STARTTLS",
                password()
            ),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        let Some(ServerSettings::Pop3(pop3)) = parse_any(&xml, "ann@example.com") else {
            panic!("expected POP3");
        };
        assert_eq!(pop3.incoming.security, Security::StartTls);
    }

    #[test]
    fn pop3_without_smtp_yields_nothing() {
        let xml = document(&server(
            "incomingServer",
            "pop3",
            "pop.example.com",
            995,
            "SSL",
            password(),
        ));
        assert_eq!(parse_any(&xml, "ann@example.com"), None);
    }

    #[test]
    fn oauth_servers_of_unknown_providers_are_skipped() {
        let xml = document(&format!(
            "{}{}{}",
            server(
                "incomingServer",
                "imap",
                "oauth.example.com",
                993,
                "SSL",
                "<authentication>OAuth2</authentication>"
            ),
            incoming("imap.example.com", 993, "SSL", "%EMAILADDRESS%"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.incoming.host, "imap.example.com");
        assert_eq!(settings.auth, Auth::Password);
    }

    #[test]
    fn oauth_is_chosen_for_a_known_provider_that_lists_it() {
        let both = "<authentication>OAuth2</authentication>\
                    <authentication>password-cleartext</authentication>";
        let xml = document(&format!(
            "{}{}",
            server("incomingServer", "imap", "imap.gmail.com", 993, "SSL", both),
            server("outgoingServer", "smtp", "smtp.gmail.com", 465, "SSL", both),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.auth, Auth::OAuth2(OAuthProvider::Google));
        assert_eq!(settings.incoming.host, "imap.gmail.com");
    }

    #[test]
    fn microsoft_oauth_only_documents_work() {
        let oauth = "<authentication>OAuth2</authentication>";
        let xml = document(&format!(
            "{}{}",
            server(
                "incomingServer",
                "imap",
                "outlook.office365.com",
                993,
                "SSL",
                oauth
            ),
            server(
                "outgoingServer",
                "smtp",
                "smtp.office365.com",
                587,
                "STARTTLS",
                oauth
            ),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.auth, Auth::OAuth2(OAuthProvider::Microsoft));
        assert_eq!(settings.outgoing.port, 587);
    }

    #[test]
    fn oauth_needs_the_smtp_server_to_offer_it_too() {
        let oauth = "<authentication>OAuth2</authentication>";
        let xml = document(&format!(
            "{}{}",
            server(
                "incomingServer",
                "imap",
                "outlook.office365.com",
                993,
                "SSL",
                oauth
            ),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        assert_eq!(parse_any(&xml, "ann@example.com"), None);
        // Another SMTP server that does offer it is used.
        let xml = document(&format!(
            "{}{}{}",
            server(
                "incomingServer",
                "imap",
                "outlook.office365.com",
                993,
                "SSL",
                oauth
            ),
            outgoing("smtp.example.com", 465, "SSL"),
            server(
                "outgoingServer",
                "smtp",
                "smtp.office365.com",
                587,
                "STARTTLS",
                oauth
            ),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.outgoing.host, "smtp.office365.com");
    }

    #[test]
    fn unsupported_authentication_methods_are_skipped() {
        let xml = document(&format!(
            "{}{}{}",
            server(
                "incomingServer",
                "imap",
                "ntlm.example.com",
                993,
                "SSL",
                "<authentication>NTLM</authentication>"
            ),
            incoming("imap.example.com", 993, "SSL", "%EMAILADDRESS%"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.incoming.host, "imap.example.com");
    }

    #[test]
    fn malformed_documents_yield_nothing() {
        assert_eq!(
            parse_any("<html><body>404</body></html>", "ann@example.com"),
            None
        );
        assert_eq!(parse_any("<clientConfig>", "ann@example.com"), None);
        assert_eq!(parse_any("", "ann@example.com"), None);
        for bad_port in ["99999", "0", "-1", "imap"] {
            let xml = document(&format!(
                "{}{}",
                incoming("imap.example.com", 993, "SSL", "%EMAILADDRESS%")
                    .replace("<port>993</port>", &format!("<port>{bad_port}</port>")),
                outgoing("smtp.example.com", 465, "SSL"),
            ));
            assert_eq!(parse_any(&xml, "ann@example.com"), None, "{bad_port}");
        }
    }

    #[test]
    fn hosts_that_are_not_public_names_are_refused() {
        for host in [
            "imap.example.com:993/x",
            "localhost",
            "127.0.0.1",
            "192.168.1.5",
            "imap",
            "user@imap.example.com",
            "-imap.example.com",
        ] {
            let xml = document(&format!(
                "{}{}",
                incoming(host, 993, "SSL", "%EMAILADDRESS%"),
                outgoing("smtp.example.com", 465, "SSL"),
            ));
            assert_eq!(parse_any(&xml, "ann@example.com"), None, "{host}");
            let xml = document(&format!(
                "{}{}",
                incoming("imap.example.com", 993, "SSL", "%EMAILADDRESS%"),
                outgoing(host, 465, "SSL"),
            ));
            assert_eq!(parse_any(&xml, "ann@example.com"), None, "{host}");
        }
        let xml = document(&format!(
            "{}{}",
            incoming("203.0.113.9", 993, "SSL", "%EMAILADDRESS%"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        // Documentation range: refused as not public.
        assert_eq!(parse_any(&xml, "ann@example.com"), None);
        let xml = document(&format!(
            "{}{}",
            incoming("8.8.4.4", 993, "SSL", "%EMAILADDRESS%"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        assert!(parse_any(&xml, "ann@example.com").is_some());
    }

    #[test]
    fn dtd_documents_are_refused() {
        let xml = r#"<?xml version="1.0"?>
<!DOCTYPE clientConfig [<!ENTITY h "imap.example.com">]>
<clientConfig><emailProvider id="x"></emailProvider></clientConfig>"#;
        assert_eq!(parse_any(xml, "ann@example.com"), None);
    }
}
