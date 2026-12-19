//! Reads a Mozilla `clientConfig` document (config-v1.1.xml).

use fluxmail_engine::normalize_issuer;
use fluxmail_proto::{
    Auth, CustomOAuth, Endpoint, ImapSettings, OAuthClientAuth, OAuthProvider, OAuthSasl,
    Pop3Retention, Pop3Settings, Security, ServerSettings,
};
use roxmltree::{Document, Node, ParsingOptions};

use crate::presets::oauth_provider;
use crate::template::{Identity, expand};
use crate::valid;

/// Documents are tiny; a larger node count is not an autoconfig document.
const NODES_LIMIT: u32 = 10_000;

/// Authentication methods a stored password can satisfy.
const PASSWORD_AUTH: [&str; 5] = [
    "password-cleartext",
    "password-encrypted",
    "plain",
    "secure",
    "ntlm",
];

/// What a document offers: the settings to use, and, when they sign in with
/// OAuth 2.0 at a server FluxMail has no client for, the same servers with a
/// password, which the document also accepts.
pub(crate) struct Parsed {
    pub(crate) settings: ServerSettings,
    pub(crate) password: Option<ServerSettings>,
}

/// The first usable account in `xml`: IMAP with its SMTP server, else POP3
/// with its SMTP server. A server is usable when its connection is
/// encrypted, its host and port are valid, and, if it lists authentication
/// methods, one of them is OAuth 2.0 or takes a password. A pair shares one
/// sign-in: OAuth 2.0 when both servers offer it, else a password. The
/// provider is FluxMail's own when it knows the server's host, else the one
/// the document's `<oAuth2>` element describes (issuer, scope, authURL and
/// tokenURL, which Thunderbird's database carries), as a custom provider
/// whose client the person registers; a pair that could also sign in with a
/// password reports it as [`Parsed::password`]. The login name is the
/// incoming server's. `None` when the document is not valid XML or lacks a
/// usable pair.
pub(crate) fn parse(xml: &str, identity: &Identity<'_>) -> Option<Parsed> {
    let options = ParsingOptions {
        nodes_limit: NODES_LIMIT,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(xml, options).ok()?;
    let oauth = oauth2(&document);
    let oauth = oauth.as_ref();
    let outgoing = servers(&document, "outgoingServer", "smtp", identity, oauth);
    ["imap", "pop3"].into_iter().find_map(|protocol| {
        let first = pair(&document, protocol, &outgoing, identity, oauth, |_| true)?;
        let password = matches!(first.auth, Auth::OAuth2(OAuthProvider::Custom(_)))
            .then(|| {
                pair(&document, protocol, &outgoing, identity, oauth, |auth| {
                    *auth == Auth::Password
                })
            })
            .flatten()
            .map(|pair| settings(protocol, pair));
        Some(Parsed {
            settings: settings(protocol, first),
            password,
        })
    })
}

/// The first CardDAV server a Mozilla `clientConfig` document names:
/// `<addressBook type="carddav"><url>…</url></addressBook>`. Placeholders
/// expand as in the mail servers, and only an `https` URL is returned.
pub(crate) fn carddav(xml: &str, identity: &Identity<'_>) -> Option<String> {
    let options = ParsingOptions {
        nodes_limit: NODES_LIMIT,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(xml, options).ok()?;
    document
        .descendants()
        .filter(|node| {
            node.has_tag_name("addressBook")
                && node
                    .attribute("type")
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("carddav"))
        })
        .filter_map(|node| child_text(node, "url"))
        .map(|url| expand(url, identity))
        .find(|url| valid::https_host(url).is_some())
}

/// The account `pair` of the `protocol` servers.
fn settings(protocol: &str, pair: Pair) -> ServerSettings {
    if protocol == "imap" {
        return ServerSettings::Imap(ImapSettings {
            incoming: pair.incoming,
            outgoing: pair.outgoing,
            username: pair.username,
            auth: pair.auth,
            sieve: None,
        });
    }
    ServerSettings::Pop3(Pop3Settings {
        incoming: pair.incoming,
        outgoing: pair.outgoing,
        username: pair.username,
        auth: pair.auth,
        // Deleting mail from the server is the person's decision.
        retention: Pop3Retention::Keep,
        sieve: None,
    })
}

/// The OAuth 2.0 server of the document's `<oAuth2>` element, as a custom
/// provider without a client: the person registers the app at the server and
/// adds the client id. `None` unless the element names https authorization
/// and token endpoints. The identity of the person who signed in is read from
/// the identity token, so the scopes get `openid` and `email` when the
/// document leaves them out.
fn oauth2(document: &Document<'_>) -> Option<OAuthProvider> {
    let node = document
        .descendants()
        .find(|node| node.has_tag_name("oAuth2"))?;
    let https = |name: &str| {
        child_text(node, name)
            .filter(|url| valid::https_host(url).is_some())
            .map(str::to_owned)
    };
    let authorization_endpoint = https("authURL")?;
    let token_endpoint = https("tokenURL")?;
    let mut scopes: Vec<String> = child_text(node, "scope")
        .map(|scope| {
            scope
                .split_whitespace()
                .filter(|scope| !scope.chars().any(char::is_control))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    for identity in ["openid", "email"] {
        if !scopes.iter().any(|scope| scope == identity) {
            scopes.push(identity.to_owned());
        }
    }
    Some(OAuthProvider::Custom(Box::new(CustomOAuth {
        issuer: child_text(node, "issuer").and_then(|issuer| normalize_issuer(issuer).ok()),
        authorization_endpoint,
        token_endpoint,
        revocation_endpoint: None,
        device_authorization_endpoint: None,
        userinfo_endpoint: None,
        client_id: String::new(),
        client_secret: None,
        scopes,
        sasl: OAuthSasl::Auto,
        client_auth: OAuthClientAuth::Post,
        registration_endpoint: None,
        auth_methods_supported: Vec::new(),
        initial_access_token: None,
        private_key: None,
        private_key_id: None,
    })))
}

struct Pair {
    incoming: Endpoint,
    outgoing: Endpoint,
    username: String,
    auth: Auth,
}

/// The first `protocol` server that some SMTP server can sign in with the
/// same way, among the ways `allowed` lets.
fn pair(
    document: &Document<'_>,
    protocol: &str,
    outgoing: &[Server],
    identity: &Identity<'_>,
    oauth: Option<&OAuthProvider>,
    allowed: impl Fn(&Auth) -> bool,
) -> Option<Pair> {
    servers(document, "incomingServer", protocol, identity, oauth)
        .into_iter()
        .find_map(|incoming| {
            incoming
                .sign_ins()
                .into_iter()
                .filter(&allowed)
                .find_map(|auth| {
                    let smtp = outgoing.iter().find(|server| server.accepts(&auth))?;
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
    /// The OAuth 2.0 provider the server lists and FluxMail can sign in
    /// with: its own for a host it knows, else the document's `<oAuth2>`.
    oauth: Option<OAuthProvider>,
}

impl Server {
    /// How this server can be signed in to, best first.
    fn sign_ins(&self) -> Vec<Auth> {
        let mut auths = Vec::with_capacity(2);
        if let Some(provider) = &self.oauth {
            auths.push(Auth::OAuth2(provider.clone()));
        }
        if self.password {
            auths.push(Auth::Password);
        }
        auths
    }

    fn accepts(&self, auth: &Auth) -> bool {
        match auth {
            Auth::Password => self.password,
            Auth::OAuth2(provider) => self.oauth.as_ref() == Some(provider),
            // A published document describes a password or an OAuth sign-in,
            // never a person's own token or certificate.
            Auth::Token | Auth::ClientCertificate(_) => false,
        }
    }
}

/// Every usable `tag` server of `protocol`, in document order.
fn servers(
    document: &Document<'_>,
    tag: &str,
    protocol: &str,
    identity: &Identity<'_>,
    oauth: Option<&OAuthProvider>,
) -> Vec<Server> {
    document
        .descendants()
        .filter(|node| node.has_tag_name(tag) && node.attribute("type") == Some(protocol))
        .filter_map(|node| server(node, identity, oauth))
        .collect()
}

fn server(
    node: Node<'_, '_>,
    identity: &Identity<'_>,
    document_oauth: Option<&OAuthProvider>,
) -> Option<Server> {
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
    let oauth = oauth
        .then(|| oauth_provider(&host).or_else(|| document_oauth.cloned()))
        .flatten();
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
        parse_full(xml, address).map(|parsed| parsed.settings)
    }

    fn parse_full(xml: &str, address: &str) -> Option<Parsed> {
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

    const OAUTH2_ELEMENT: &str = "<oAuth2>\
        <issuer>id.example.com</issuer>\
        <scope>mail offline_access</scope>\
        <authURL>https://id.example.com/oauth/authorize</authURL>\
        <tokenURL>https://id.example.com/oauth/token</tokenURL>\
        </oAuth2>";

    fn oauth_pair(element: &str, methods: &str) -> String {
        document(&format!(
            "{element}{}{}",
            server(
                "incomingServer",
                "imap",
                "imap.example.com",
                993,
                "SSL",
                methods
            ),
            server(
                "outgoingServer",
                "smtp",
                "smtp.example.com",
                465,
                "SSL",
                methods
            ),
        ))
    }

    fn custom(settings: &ServerSettings) -> CustomOAuth {
        match settings.auth() {
            Auth::OAuth2(OAuthProvider::Custom(custom)) => *custom,
            other => panic!("not a custom OAuth provider: {other:?}"),
        }
    }

    #[test]
    fn the_oauth2_element_names_the_provider_of_an_unknown_host() {
        let xml = oauth_pair(OAUTH2_ELEMENT, "<authentication>OAuth2</authentication>");
        let parsed = parse_full(&xml, "ann@example.com").unwrap();
        let custom = custom(&parsed.settings);
        assert_eq!(custom.issuer.as_deref(), Some("https://id.example.com"));
        assert_eq!(
            custom.authorization_endpoint,
            "https://id.example.com/oauth/authorize"
        );
        assert_eq!(custom.token_endpoint, "https://id.example.com/oauth/token");
        // The identity scopes are added: the address comes from the id token.
        assert_eq!(custom.scopes, ["mail", "offline_access", "openid", "email"]);
        // The person registers the client; the document cannot give one.
        assert_eq!(custom.client_id, "");
        assert_eq!(custom.client_secret, None);
        assert_eq!(custom.sasl, OAuthSasl::Auto);
        // Nothing else to sign in with: no password alternative.
        assert_eq!(parsed.password, None);
        let ServerSettings::Imap(imap) = parsed.settings else {
            panic!("imap");
        };
        assert_eq!(imap.incoming.host, "imap.example.com");
        assert_eq!(imap.username, "ann@example.com");
    }

    #[test]
    fn a_document_that_also_takes_a_password_offers_it_as_the_alternative() {
        let both = "<authentication>OAuth2</authentication>\
                    <authentication>password-cleartext</authentication>";
        let xml = oauth_pair(OAUTH2_ELEMENT, both);
        let parsed = parse_full(&xml, "ann@example.com").unwrap();
        assert!(matches!(
            parsed.settings.auth(),
            Auth::OAuth2(OAuthProvider::Custom(_))
        ));
        let Some(ServerSettings::Imap(password)) = parsed.password else {
            panic!("no password alternative");
        };
        assert_eq!(password.auth, Auth::Password);
        assert_eq!(password.incoming.host, "imap.example.com");
        assert_eq!(password.outgoing.host, "smtp.example.com");
    }

    #[test]
    fn an_oauth2_element_without_https_endpoints_is_not_a_provider() {
        let oauth = "<authentication>OAuth2</authentication>";
        for element in [
            "<oAuth2><authURL>http://id.example.com/a</authURL>\
             <tokenURL>https://id.example.com/t</tokenURL></oAuth2>",
            "<oAuth2><authURL>https://id.example.com/a</authURL></oAuth2>",
            "<oAuth2><scope>mail</scope><authURL>https://user@id.example.com/a</authURL>\
             <tokenURL>https://id.example.com/t</tokenURL></oAuth2>",
        ] {
            assert_eq!(
                parse_any(&oauth_pair(element, oauth), "ann@example.com"),
                None,
                "{element}"
            );
        }
        // With a password to fall back to, that is what the account gets.
        let both = "<authentication>OAuth2</authentication>\
                    <authentication>password-cleartext</authentication>";
        let xml = oauth_pair("<oAuth2><authURL>http://x/a</authURL></oAuth2>", both);
        assert_eq!(
            parse_for(&xml, "ann@example.com").unwrap().auth,
            Auth::Password
        );
    }

    #[test]
    fn the_oauth2_element_does_not_replace_a_known_provider() {
        let oauth = "<authentication>OAuth2</authentication>";
        let xml = document(&format!(
            "{OAUTH2_ELEMENT}{}{}",
            server(
                "incomingServer",
                "imap",
                "imap.gmail.com",
                993,
                "SSL",
                oauth
            ),
            server(
                "outgoingServer",
                "smtp",
                "smtp.gmail.com",
                465,
                "SSL",
                oauth
            ),
        ));
        assert_eq!(
            parse_for(&xml, "ann@example.com").unwrap().auth,
            Auth::OAuth2(OAuthProvider::Google)
        );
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
                "<authentication>GSSAPI</authentication>"
            ),
            incoming("imap.example.com", 993, "SSL", "%EMAILADDRESS%"),
            outgoing("smtp.example.com", 465, "SSL"),
        ));
        let settings = parse_for(&xml, "ann@example.com").unwrap();
        assert_eq!(settings.incoming.host, "imap.example.com");
    }

    #[test]
    fn carddav_address_books_expand_and_require_https() {
        let address = EmailAddress::parse("ann@example.com").unwrap();
        let identity = Identity::new(&address).unwrap();
        let xml = document(
            r#"<addressBook type="carddav"><url>https://dav.example.org/%EMAILDOMAIN%/</url></addressBook>"#,
        );
        assert_eq!(
            carddav(&xml, &identity).as_deref(),
            Some("https://dav.example.org/example.com/")
        );
        for bad in [
            r#"<addressBook type="carddav"><url>http://dav.example.org/</url></addressBook>"#,
            r#"<addressBook type="carddav"><url>https://localhost/</url></addressBook>"#,
            r#"<addressBook type="caldav"><url>https://dav.example.org/</url></addressBook>"#,
        ] {
            assert_eq!(carddav(&document(bad), &identity), None, "{bad}");
        }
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
