use std::borrow::Cow;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};

use crate::{EmailAddress, KeyId};

/// How a connection to a mail server is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    /// TLS from the first byte (IMAP 993, POP3 995, SMTP 465).
    Tls,
    /// A plain connection upgraded with STARTTLS (STLS for POP3) before
    /// anything else is sent (IMAP 143, POP3 110, SMTP 587, ManageSieve
    /// 4190). A server that does not offer it is refused.
    StartTls,
    /// No encryption at all. Mail, and unless the server offers a
    /// challenge-response mechanism (SCRAM, CRAM-MD5), the password, cross the
    /// network readable by anyone on the path. Only for a server the person
    /// configures by hand, such as one on a trusted LAN or behind a VPN:
    /// discovery never proposes it, and an OAuth 2.0 token is never sent over
    /// it.
    Plain,
}

/// One server an account talks to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Endpoint {
    /// A host name or IP address, without scheme or port.
    pub host: String,
    pub port: u16,
    pub security: Security,
}

/// How an access token of a [`CustomOAuth`] provider is presented to a mail
/// server in SASL (IMAP, POP3, SMTP, ManageSieve). HTTP protocols send it as
/// a bearer token whatever this says.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum OAuthSasl {
    /// The mechanism the server offers: `OAUTHBEARER` or `XOAUTH2`, in the
    /// order each protocol prefers.
    #[default]
    Auto,
    /// `XOAUTH2`, which Google, Microsoft and Yahoo defined and many others
    /// copied.
    XOAuth2,
    /// `OAUTHBEARER` (RFC 7628), the standard one.
    OAuthBearer,
}

/// How a client with a secret proves it at the token endpoint (RFC 6749
/// section 2.3.1). A client without a secret names itself in the request
/// body whichever this says.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum OAuthClientAuth {
    /// In the request body (`client_secret_post`), which most providers
    /// accept.
    #[default]
    Post,
    /// With HTTP Basic (`client_secret_basic`), the method every server has
    /// to support.
    Basic,
    /// A signed JWT (`private_key_jwt`, RFC 7523 section 2.2, OpenID Connect
    /// Core section 9): each token, refresh and revocation request carries
    /// an assertion signed with [`CustomOAuth::private_key`], and no secret
    /// is sent. The server holds the matching public key.
    PrivateKeyJwt,
}

/// An OAuth 2.0 authorization server FluxMail has no built-in entry for: a
/// company's identity provider, a self-hosted one. Found by
/// [`Query::DiscoverOAuth`](crate::Query::DiscoverOAuth) from its issuer
/// (RFC 8414, OpenID Connect Discovery) or typed in by hand.
///
/// Sign-in is the authorization code flow with PKCE `S256` and a loopback
/// redirect, and the device authorization grant (RFC 8628) when
/// [`device_authorization_endpoint`](Self::device_authorization_endpoint) is
/// set. Every endpoint is an `https` address.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CustomOAuth {
    /// The issuer identifier (RFC 8414 section 2), an `https` address
    /// without query or fragment. It names the server in messages and is
    /// what the grant belongs to; `None` for endpoints typed in by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// Where the person is sent to sign in.
    pub authorization_endpoint: String,
    /// Where codes and refresh tokens are traded for access tokens.
    pub token_endpoint: String,
    /// Where a removed account's grant is given back (RFC 7009); without
    /// one the grant stays until the person withdraws it at the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
    /// The device authorization endpoint (RFC 8628); without one the
    /// provider offers no device code sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_authorization_endpoint: Option<String>,
    /// OpenID Connect's user information endpoint, asked for the address
    /// that signed in when the token answer carries no identity token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub userinfo_endpoint: Option<String>,
    /// The app's registration at the server; empty until the person gives
    /// one, which discovery cannot.
    pub client_id: String,
    /// The registration's secret, when it has one. A secret of an installed
    /// app is not confidential, but when there is one the engine keeps it in
    /// its secret store, not in the account settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// The scopes asked for: the mail access the server defines, and
    /// `openid email` for the address that signed in, `offline_access`
    /// where the server needs it for a refresh token.
    #[serde(default)]
    pub scopes: Vec<String>,
    /// How the access token is presented to IMAP, POP3, SMTP and
    /// ManageSieve servers.
    #[serde(default)]
    pub sasl: OAuthSasl,
    #[serde(default)]
    pub client_auth: OAuthClientAuth,
    /// Where the server registers clients on request (RFC 7591), from its
    /// metadata. A provider that has no [`client_id`](Self::client_id) is
    /// registered here before the first sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    /// The `token_endpoint_auth_methods_supported` of the server's metadata
    /// (RFC 8414 section 2); empty when it names none. Registration picks
    /// the method the new client authenticates with from it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auth_methods_supported: Vec<String>,
    /// The bearer token the server requires for registering clients (RFC
    /// 7591 section 3.1). Like the client secret it is used for the
    /// sign-in's registration and kept out of settings and events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_access_token: Option<String>,
    /// The private key of a [`OAuthClientAuth::PrivateKeyJwt`] client, a
    /// PKCS #8 PEM (RSA, signing `RS256`, or P-256, signing `ES256`). Kept
    /// in the secret store with the grant, never in settings or events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
    /// The `kid` the server knows the public key of
    /// [`private_key`](Self::private_key) by, when it needs one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_id: Option<String>,
}

impl CustomOAuth {
    /// Whether the client holds a credential that belongs in the secret
    /// store and nowhere else.
    pub fn holds_secret(&self) -> bool {
        self.client_secret.is_some()
            || self.initial_access_token.is_some()
            || self.private_key.is_some()
    }
}

impl fmt::Debug for CustomOAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomOAuth")
            .field("issuer", &self.issuer)
            .field("authorization_endpoint", &self.authorization_endpoint)
            .field("token_endpoint", &self.token_endpoint)
            .field("revocation_endpoint", &self.revocation_endpoint)
            .field(
                "device_authorization_endpoint",
                &self.device_authorization_endpoint,
            )
            .field("userinfo_endpoint", &self.userinfo_endpoint)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("scopes", &self.scopes)
            .field("sasl", &self.sasl)
            .field("client_auth", &self.client_auth)
            .field("registration_endpoint", &self.registration_endpoint)
            .field("auth_methods_supported", &self.auth_methods_supported)
            .field(
                "initial_access_token",
                &self.initial_access_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "private_key",
                &self.private_key.as_ref().map(|_| "<redacted>"),
            )
            .field("private_key_id", &self.private_key_id)
            .finish()
    }
}

/// A provider FluxMail can sign in to with OAuth 2.0.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthProvider {
    /// Gmail and Google Workspace.
    Google,
    /// Outlook.com, Hotmail and Microsoft 365.
    Microsoft,
    /// Yahoo Mail.
    Yahoo,
    /// AOL Mail. It signs in through the same identity infrastructure as
    /// Yahoo, but with its own endpoints and its own client registration.
    Aol,
    /// Yandex Mail.
    Yandex,
    /// Fastmail, read and sent over JMAP.
    Fastmail,
    /// Any other authorization server, described by its endpoints.
    Custom(Box<CustomOAuth>),
}

impl OAuthProvider {
    /// This provider as the account settings and events hold it: a custom
    /// client's secrets (its client secret, registration token and private
    /// key) are kept in the secret store and shown nowhere else. Borrowed
    /// when there is nothing to leave out.
    pub fn without_secret(&self) -> Cow<'_, Self> {
        match self {
            Self::Custom(custom) if custom.holds_secret() => {
                Cow::Owned(Self::Custom(Box::new(CustomOAuth {
                    client_secret: None,
                    initial_access_token: None,
                    private_key: None,
                    ..(**custom).clone()
                })))
            }
            _ => Cow::Borrowed(self),
        }
    }
}

/// How an account proves who it is to its servers. The secret itself is
/// never part of the settings: the engine keeps it in its secret store.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Auth {
    /// A password or app password (SASL PLAIN / LOGIN, HTTP Basic).
    Password,
    /// A static API token sent as an HTTP bearer token (JMAP only, such as
    /// a Fastmail API token). Kept and given like a password.
    Token,
    /// OAuth 2.0 with the provider (SASL XOAUTH2 / OAUTHBEARER, HTTP
    /// bearer). Granted with [`Command::Authorize`](crate::Command::Authorize).
    OAuth2(OAuthProvider),
    /// A TLS client certificate, one of the engine's S/MIME keys with its
    /// private part held: presented during the handshake (and named by
    /// SASL EXTERNAL on the mail protocols). No secret is kept for the
    /// account; the key stays in the key store.
    ClientCertificate(KeyId),
}

impl Auth {
    /// Whether the account is configured with a secret the person types.
    pub const fn takes_secret(&self) -> bool {
        matches!(self, Self::Password | Self::Token)
    }
}

/// An IMAP account: mail read over IMAP, sent over SMTP.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImapSettings {
    pub incoming: Endpoint,
    /// The SMTP submission server.
    pub outgoing: Endpoint,
    /// The login name on every server; often the address itself.
    pub username: String,
    pub auth: Auth,
    /// The ManageSieve server (RFC 5804) holding the account's filters;
    /// `None` when the account has none.
    pub sieve: Option<Endpoint>,
}

/// What happens to a message on the POP3 server once it is stored here. It
/// alone decides whether the message is deleted there: a server's
/// announcement that it deletes mail by itself (`EXPIRE`, RFC 2449) does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pop3Retention {
    /// Delete it from the server as soon as it is stored here.
    DeleteAfterDownload,
    /// Never delete it from the server.
    Keep,
    /// Delete it from the server this many days after it was downloaded.
    DeleteAfterDays(u16),
    /// Delete it from the server once it is deleted here: gone, or in the
    /// account's trash.
    DeleteWhenDeletedLocally,
}

/// A POP3 account: mail downloaded from one inbox over POP3, sent over
/// SMTP. Every other folder (sent, drafts, trash, the person's own) exists
/// only on this device.
///
/// Settings stored before [`Pop3Retention`] existed carry
/// `"leave_on_server": bool` instead of `retention`: `true` reads as
/// [`Keep`](Pop3Retention::Keep), `false` as
/// [`DeleteAfterDownload`](Pop3Retention::DeleteAfterDownload).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "StoredPop3Settings")]
pub struct Pop3Settings {
    pub incoming: Endpoint,
    /// The SMTP submission server.
    pub outgoing: Endpoint,
    pub username: String,
    pub auth: Auth,
    /// What happens to downloaded messages on the server.
    pub retention: Pop3Retention,
    /// The ManageSieve server (RFC 5804) holding the account's filters;
    /// `None` when the account has none, and the engine then runs the
    /// account's rules itself while the app runs
    /// ([`RuleHost::Local`](crate::RuleHost::Local)).
    #[serde(default)]
    pub sieve: Option<Endpoint>,
}

/// The settings as stored: with `retention`, or in the older form with
/// `leave_on_server`.
#[derive(Deserialize)]
struct StoredPop3Settings {
    incoming: Endpoint,
    outgoing: Endpoint,
    username: String,
    auth: Auth,
    retention: Option<Pop3Retention>,
    leave_on_server: Option<bool>,
    #[serde(default)]
    sieve: Option<Endpoint>,
}

impl TryFrom<StoredPop3Settings> for Pop3Settings {
    type Error = &'static str;

    fn try_from(stored: StoredPop3Settings) -> Result<Self, Self::Error> {
        let retention = stored
            .retention
            .or(stored.leave_on_server.map(|keep| {
                if keep {
                    Pop3Retention::Keep
                } else {
                    Pop3Retention::DeleteAfterDownload
                }
            }))
            .ok_or("missing field `retention`")?;
        Ok(Self {
            incoming: stored.incoming,
            outgoing: stored.outgoing,
            username: stored.username,
            auth: stored.auth,
            retention,
            sieve: stored.sieve,
        })
    }
}

/// A JMAP account (RFC 8620, 8621): mail read and sent over JMAP.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JmapSettings {
    /// The JMAP session resource, such as
    /// `https://api.fastmail.com/jmap/session`. HTTPS only.
    pub session_url: String,
    pub username: String,
    pub auth: Auth,
    /// The JMAP account to open when the server offers several mail
    /// accounts: a shared or delegated one (`isPersonal` false), or a
    /// personal one that is not the primary. `None` chooses the primary on
    /// first use. The local cache remains bound to that mailbox until the
    /// person explicitly switches, even if the server changes its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// A Microsoft Graph account (Outlook.com, Microsoft 365): mail read and
/// sent over Graph.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize)]
pub struct GraphSettings {
    /// The mailbox to open: a shared mailbox, or another person's, that the
    /// signed-in person has been given access to. `None` opens the
    /// signed-in person's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<EmailAddress>,
}

impl<'de> Deserialize<'de> for GraphSettings {
    /// Reads `{"mailbox": …}`, and reads a missing or `null` `data` as
    /// "no fields": older versions wrote Graph as a variant without data
    /// (`{"protocol": "graph"}`), and stored settings still look like that.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            #[serde(default)]
            mailbox: Option<EmailAddress>,
        }
        Ok(
            Option::<Fields>::deserialize(deserializer)?.map_or_else(Self::default, |fields| {
                Self {
                    mailbox: fields.mailbox,
                }
            }),
        )
    }
}

impl GraphSettings {
    /// How a Graph account signs in.
    pub const AUTH: Auth = Auth::OAuth2(OAuthProvider::Microsoft);
}

/// Where Gmail reports changes without a public endpoint: a Cloud Pub/Sub
/// topic and a pull subscription on it, both in the Google Cloud project of
/// the person who runs the app. Gmail publishes to the topic (the account
/// grants `gmail-api-push@system.gserviceaccount.com` the Publisher role on
/// it) and the app pulls the subscription with the account's own grant.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GmailPubSub {
    /// The topic's full name: `projects/{project}/topics/{topic}`.
    pub topic: String,
    /// A pull subscription on the topic, by its full name:
    /// `projects/{project}/subscriptions/{subscription}`.
    pub subscription: String,
}

/// A Gmail or Google Workspace account: mail read and sent over the Gmail
/// API.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize)]
pub struct GmailSettings {
    /// Push through Cloud Pub/Sub. `None` leaves the account to poll.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pubsub: Option<GmailPubSub>,
}

impl<'de> Deserialize<'de> for GmailSettings {
    /// Reads `{"pubsub": …}`, and reads a missing or `null` `data` as "no
    /// fields": older versions wrote Gmail as a variant without data
    /// (`{"protocol": "gmail"}`), and stored settings still look like that.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            #[serde(default)]
            pubsub: Option<GmailPubSub>,
        }
        Ok(
            Option::<Fields>::deserialize(deserializer)?.map_or_else(Self::default, |fields| {
                Self {
                    pubsub: fields.pubsub,
                }
            }),
        )
    }
}

impl GmailSettings {
    /// How a Gmail account signs in.
    pub const AUTH: Auth = Auth::OAuth2(OAuthProvider::Google);

    /// Where a person makes an app password for their Google account.
    pub const APP_PASSWORDS_URL: &str = "https://myaccount.google.com/apppasswords";

    /// The mailbox of `address` reached with an app password. The Gmail API
    /// takes none; Gmail's IMAP and SMTP servers do.
    pub fn with_app_password(address: &EmailAddress) -> ServerSettings {
        let tls = |host: &str, port| Endpoint {
            host: host.to_owned(),
            port,
            security: Security::Tls,
        };
        ServerSettings::Imap(ImapSettings {
            incoming: tls("imap.gmail.com", 993),
            outgoing: tls("smtp.gmail.com", 465),
            username: address.as_str().to_owned(),
            auth: Auth::Password,
            sieve: None,
        })
    }
}

/// Where an account's mail lives and how the engine reaches it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "protocol", content = "data", rename_all = "snake_case")]
pub enum ServerSettings {
    Imap(ImapSettings),
    Pop3(Pop3Settings),
    Jmap(JmapSettings),
    /// Microsoft Graph (Outlook.com, Microsoft 365): mail read and sent over
    /// Graph, always signed in with [`OAuthProvider::Microsoft`].
    Graph(GraphSettings),
    /// Gmail and Google Workspace: mail read and sent over the Gmail API,
    /// always signed in with [`OAuthProvider::Google`].
    Gmail(GmailSettings),
}

impl ServerSettings {
    /// How the account signs in.
    pub fn auth(&self) -> Auth {
        match self {
            Self::Imap(imap) => imap.auth.clone(),
            Self::Pop3(pop3) => pop3.auth.clone(),
            Self::Jmap(jmap) => jmap.auth.clone(),
            Self::Graph(_) => GraphSettings::AUTH,
            Self::Gmail(_) => GmailSettings::AUTH,
        }
    }

    /// The login name, for protocols that have one.
    pub fn username(&self) -> Option<&str> {
        match self {
            Self::Imap(imap) => Some(&imap.username),
            Self::Pop3(pop3) => Some(&pop3.username),
            Self::Jmap(jmap) => Some(&jmap.username),
            Self::Graph(_) | Self::Gmail(_) => None,
        }
    }

    /// Whether a server of the account is reached without any encryption
    /// ([`Security::Plain`]).
    pub fn is_unencrypted(&self) -> bool {
        let plain = |endpoint: &Endpoint| endpoint.security == Security::Plain;
        match self {
            Self::Imap(imap) => {
                plain(&imap.incoming)
                    || plain(&imap.outgoing)
                    || imap.sieve.as_ref().is_some_and(plain)
            }
            Self::Pop3(pop3) => {
                plain(&pop3.incoming)
                    || plain(&pop3.outgoing)
                    || pop3.sieve.as_ref().is_some_and(plain)
            }
            Self::Jmap(_) | Self::Graph(_) | Self::Gmail(_) => false,
        }
    }

    /// The ManageSieve server holding the account's filters; `None` when the
    /// account has none, or its protocol keeps rules another way.
    pub const fn sieve(&self) -> Option<&Endpoint> {
        match self {
            Self::Imap(imap) => imap.sieve.as_ref(),
            Self::Pop3(pop3) => pop3.sieve.as_ref(),
            Self::Jmap(_) | Self::Graph(_) | Self::Gmail(_) => None,
        }
    }

    /// The SMTP server mail is sent through; `None` when the protocol sends
    /// mail itself (JMAP, Graph, Gmail).
    pub const fn smtp(&self) -> Option<&Endpoint> {
        match self {
            Self::Imap(imap) => Some(&imap.outgoing),
            Self::Pop3(pop3) => Some(&pop3.outgoing),
            Self::Jmap(_) | Self::Graph(_) | Self::Gmail(_) => None,
        }
    }
}

/// What an account does with a read receipt (MDN, RFC 8098) that a message
/// it received asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptPolicy {
    /// Never send one: the engine ignores the request, and
    /// [`Command::SendReceipt`](crate::Command::SendReceipt) is refused.
    Never,
    /// Send one only when the person asks for it
    /// ([`Command::SendReceipt`](crate::Command::SendReceipt)).
    #[default]
    Ask,
    /// Send one automatically the first time the person opens the message,
    /// except where RFC 8098 section 2.1 forbids sending without asking: a
    /// message from a mailing list or bulk sender, an automatic message,
    /// and one whose `Disposition-Notification-To` address differs from its
    /// `Return-Path`. Those stay with [`Ask`](Self::Ask).
    Always,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVERS: &str = r#""incoming":{"host":"pop.example.com","port":995,"security":"tls"},
        "outgoing":{"host":"smtp.example.com","port":465,"security":"tls"},
        "username":"ada","auth":{"type":"password"}"#;

    fn parse(extra: &str) -> Result<Pop3Settings, serde_json::Error> {
        serde_json::from_str(&format!("{{{SERVERS}{extra}}}"))
    }

    #[test]
    fn settings_stored_with_leave_on_server_read_as_a_retention() {
        assert_eq!(
            parse(r#","leave_on_server":true"#).unwrap().retention,
            Pop3Retention::Keep
        );
        assert_eq!(
            parse(r#","leave_on_server":false"#).unwrap().retention,
            Pop3Retention::DeleteAfterDownload
        );
        // The older form inside a whole account's settings.
        let stored =
            format!(r#"{{"protocol":"pop3","data":{{{SERVERS},"leave_on_server":true}}}}"#);
        let ServerSettings::Pop3(settings) = serde_json::from_str(&stored).unwrap() else {
            panic!("not POP3 settings");
        };
        assert_eq!(settings.retention, Pop3Retention::Keep);
    }

    #[test]
    fn a_retention_wins_over_a_leftover_leave_on_server() {
        let settings =
            parse(r#","retention":{"delete_after_days":30},"leave_on_server":true"#).unwrap();
        assert_eq!(settings.retention, Pop3Retention::DeleteAfterDays(30));
    }

    #[test]
    fn settings_without_any_retention_are_refused() {
        let error = parse("").unwrap_err().to_string();
        assert!(error.contains("retention"), "{error}");
    }

    #[test]
    fn every_retention_round_trips_and_is_written_as_retention() {
        for retention in [
            Pop3Retention::DeleteAfterDownload,
            Pop3Retention::Keep,
            Pop3Retention::DeleteAfterDays(14),
            Pop3Retention::DeleteWhenDeletedLocally,
        ] {
            let settings = parse(&format!(
                r#","retention":{}"#,
                serde_json::to_string(&retention).unwrap()
            ))
            .unwrap();
            assert_eq!(settings.retention, retention);
            let text = serde_json::to_string(&settings).unwrap();
            assert!(!text.contains("leave_on_server"), "{text}");
            assert_eq!(
                serde_json::from_str::<Pop3Settings>(&text).unwrap(),
                settings
            );
        }
    }

    fn custom() -> CustomOAuth {
        CustomOAuth {
            issuer: Some("https://id.example.org".to_owned()),
            authorization_endpoint: "https://id.example.org/authorize".to_owned(),
            token_endpoint: "https://id.example.org/token".to_owned(),
            revocation_endpoint: None,
            device_authorization_endpoint: None,
            userinfo_endpoint: None,
            client_id: "app".to_owned(),
            client_secret: Some("hunter2".to_owned()),
            scopes: vec!["mail".to_owned()],
            sasl: OAuthSasl::Auto,
            client_auth: OAuthClientAuth::Post,
            registration_endpoint: Some("https://id.example.org/register".to_owned()),
            auth_methods_supported: vec!["none".to_owned(), "client_secret_basic".to_owned()],
            initial_access_token: Some("registration-token".to_owned()),
            private_key: Some("-----BEGIN PRIVATE KEY-----".to_owned()),
            private_key_id: Some("key-1".to_owned()),
        }
    }

    #[test]
    fn a_built_in_provider_is_still_stored_as_its_name() {
        let json = serde_json::to_string(&Auth::OAuth2(OAuthProvider::Google)).unwrap();
        assert_eq!(json, r#"{"type":"o_auth2","data":"google"}"#);
        let back: Auth = serde_json::from_str(&json).unwrap();
        assert_eq!(back, Auth::OAuth2(OAuthProvider::Google));
    }

    #[test]
    fn a_custom_provider_stored_without_optional_fields_reads_with_their_defaults() {
        let json = r#"{"type":"o_auth2","data":{"custom":{
            "authorization_endpoint":"https://id.example.org/authorize",
            "token_endpoint":"https://id.example.org/token",
            "client_id":"app"}}}"#;
        let Auth::OAuth2(OAuthProvider::Custom(provider)) = serde_json::from_str(json).unwrap()
        else {
            panic!("not a custom provider");
        };
        assert_eq!(provider.issuer, None);
        assert_eq!(provider.client_secret, None);
        assert_eq!(provider.scopes, Vec::<String>::new());
        assert_eq!(provider.sasl, OAuthSasl::Auto);
        assert_eq!(provider.client_auth, OAuthClientAuth::Post);
        assert_eq!(provider.registration_endpoint, None);
        assert!(provider.auth_methods_supported.is_empty());
        assert!(!provider.holds_secret());
    }

    #[test]
    fn a_custom_provider_round_trips_and_its_secret_stays_out_of_debug_output() {
        let auth = Auth::OAuth2(OAuthProvider::Custom(Box::new(custom())));
        let json = serde_json::to_string(&auth).unwrap();
        assert_eq!(serde_json::from_str::<Auth>(&json).unwrap(), auth);
        let debug = format!("{auth:?}");
        for secret in ["hunter2", "registration-token", "BEGIN PRIVATE KEY"] {
            assert!(!debug.contains(secret), "{debug}");
        }
    }

    #[test]
    fn every_credential_of_a_custom_provider_is_left_out_of_the_settings() {
        let provider = OAuthProvider::Custom(Box::new(custom()));
        let OAuthProvider::Custom(bare) = provider.without_secret().into_owned() else {
            panic!("not a custom provider");
        };
        assert!(!bare.holds_secret());
        assert_eq!(bare.client_id, "app");
        assert_eq!(bare.private_key_id.as_deref(), Some("key-1"));
        assert_eq!(
            bare.registration_endpoint.as_deref(),
            Some("https://id.example.org/register")
        );
        let json = serde_json::to_string(&Auth::OAuth2(OAuthProvider::Custom(bare))).unwrap();
        for secret in ["hunter2", "registration-token", "PRIVATE KEY"] {
            assert!(!json.contains(secret), "{json}");
        }
    }
}
