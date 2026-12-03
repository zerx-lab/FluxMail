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

/// A provider FluxMail can sign in to with OAuth 2.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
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
}

/// How an account proves who it is to its servers. The secret itself is
/// never part of the settings: the engine keeps it in its secret store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    pub const fn takes_secret(self) -> bool {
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

/// What happens to a message on the POP3 server once it is stored here.
/// A server that deletes messages on its own (`EXPIRE 0`, RFC 2449) makes
/// every policy act as [`DeleteAfterDownload`](Self::DeleteAfterDownload).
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
    pub const fn auth(&self) -> Auth {
        match self {
            Self::Imap(imap) => imap.auth,
            Self::Pop3(pop3) => pop3.auth,
            Self::Jmap(jmap) => jmap.auth,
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
}
