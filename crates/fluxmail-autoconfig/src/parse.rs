//! Reads a Mozilla `clientConfig` document (config-v1.1.xml).

use fluxmail_proto::{Endpoint, Security, ServerSettings};
use roxmltree::{Document, Node, ParsingOptions};

use crate::template::{Identity, expand};

/// Documents are tiny; a larger node count is not an autoconfig document.
const NODES_LIMIT: u32 = 10_000;

/// Authentication methods a stored password can satisfy.
const PASSWORD_AUTH: [&str; 4] = [
    "password-cleartext",
    "password-encrypted",
    "plain",
    "secure",
];

/// The first usable IMAP and SMTP servers in `xml`, with the IMAP login
/// name. A server is usable when its connection is encrypted and, if it
/// lists authentication methods, one of them takes a password. `None` when
/// the document is not valid XML or lacks either server.
pub(crate) fn parse(xml: &str, identity: &Identity<'_>) -> Option<ServerSettings> {
    let options = ParsingOptions {
        nodes_limit: NODES_LIMIT,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(xml, options).ok()?;
    let incoming = first_server(&document, "incomingServer", "imap", identity)?;
    let outgoing = first_server(&document, "outgoingServer", "smtp", identity)?;
    let username = incoming
        .username
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| identity.address().to_owned());
    Some(ServerSettings {
        incoming: incoming.endpoint,
        outgoing: outgoing.endpoint,
        username,
    })
}

struct Server {
    endpoint: Endpoint,
    username: Option<String>,
}

fn first_server(
    document: &Document<'_>,
    tag: &str,
    protocol: &str,
    identity: &Identity<'_>,
) -> Option<Server> {
    document
        .descendants()
        .filter(|node| node.has_tag_name(tag) && node.attribute("type") == Some(protocol))
        .find_map(|node| server(node, identity))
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
    if !accepts_password(node) {
        return None;
    }
    let host = expand(child_text(node, "hostname")?, identity);
    if !is_host(&host) {
        return None;
    }
    let port = child_text(node, "port")?.parse().ok()?;
    let username = child_text(node, "username").map(|template| expand(template, identity));
    Some(Server {
        endpoint: Endpoint {
            host,
            port,
            security,
        },
        username,
    })
}

fn accepts_password(node: Node<'_, '_>) -> bool {
    let mut methods = node
        .children()
        .filter(|child| child.has_tag_name("authentication"))
        .peekable();
    methods.peek().is_none()
        || methods.any(|method| {
            method.text().is_some_and(|text| {
                PASSWORD_AUTH.contains(&text.trim().to_ascii_lowercase().as_str())
            })
        })
}

/// The trimmed, non-empty text of the first child element named `name`.
fn child_text<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.children()
        .find(|child| child.has_tag_name(name))?
        .text()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// A DNS name or IPv4 address: nothing a connect call could misread as a
/// port, path or option.
fn is_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::EmailAddress;

    use super::*;

    fn parse_for(xml: &str, address: &str) -> Option<ServerSettings> {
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
        format!(
            r#"<outgoingServer type="smtp">
      <hostname>{host}</hostname><port>{port}</port>
      <socketType>{socket}</socketType>
      <username>%EMAILADDRESS%</username>
      <authentication>password-cleartext</authentication>
    </outgoingServer>"#
        )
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
        assert_eq!(parse_for(&xml, "ann@example.com"), None);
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
        assert_eq!(parse_for(&xml, "ann@example.com"), None);
    }

    #[test]
    fn missing_imap_yields_nothing() {
        let xml = document(&format!(
            r#"<incomingServer type="pop3">
              <hostname>pop.example.com</hostname><port>995</port>
              <socketType>SSL</socketType>
            </incomingServer>{}"#,
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        assert_eq!(parse_for(&xml, "ann@example.com"), None);
    }

    #[test]
    fn oauth_only_servers_are_skipped() {
        let xml = document(&format!(
            r#"<incomingServer type="imap">
              <hostname>oauth.example.com</hostname><port>993</port>
              <socketType>SSL</socketType>
              <authentication>OAuth2</authentication>
            </incomingServer>{}{}"#,
            incoming("imap.example.com", 993, "SSL", "%EMAILADDRESS%"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.incoming.host, "imap.example.com");
    }

    #[test]
    fn malformed_documents_yield_nothing() {
        assert_eq!(
            parse_for("<html><body>404</body></html>", "ann@example.com"),
            None
        );
        assert_eq!(parse_for("<clientConfig>", "ann@example.com"), None);
        assert_eq!(parse_for("", "ann@example.com"), None);
        let bad_port = document(&format!(
            "{}{}",
            incoming("imap.example.com", 993, "SSL", "%EMAILADDRESS%").replace("993", "99999"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        assert_eq!(parse_for(&bad_port, "ann@example.com"), None);
    }

    #[test]
    fn hosts_that_are_not_names_are_refused() {
        let xml = document(&format!(
            "{}{}",
            incoming("imap.example.com:993/x", 993, "SSL", "%EMAILADDRESS%"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        assert_eq!(parse_for(&xml, "ann@example.com"), None);
    }

    #[test]
    fn dtd_documents_are_refused() {
        let xml = r#"<?xml version="1.0"?>
<!DOCTYPE clientConfig [<!ENTITY h "imap.example.com">]>
<clientConfig><emailProvider id="x"></emailProvider></clientConfig>"#;
        assert_eq!(parse_for(xml, "ann@example.com"), None);
    }
}
