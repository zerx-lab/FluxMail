use serde::{Deserialize, Serialize};

use crate::KeyId;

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

/// A POP3 account: mail downloaded from one inbox over POP3, sent over
/// SMTP. Every other folder (sent, drafts, trash, the person's own) exists
/// only on this device.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Pop3Settings {
    pub incoming: Endpoint,
    /// The SMTP submission server.
    pub outgoing: Endpoint,
    pub username: String,
    pub auth: Auth,
    /// Keep downloaded messages on the server. When `false`, a message is
    /// deleted from the server once it is stored here.
    pub leave_on_server: bool,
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

/// Where an account's mail lives and how the engine reaches it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "protocol", content = "data", rename_all = "snake_case")]
pub enum ServerSettings {
    Imap(ImapSettings),
    Pop3(Pop3Settings),
    Jmap(JmapSettings),
    /// Microsoft Graph (Outlook.com, Microsoft 365): mail read and sent over
    /// Graph, always signed in with [`OAuthProvider::Microsoft`].
    Graph,
    /// Gmail and Google Workspace: mail read and sent over the Gmail API,
    /// always signed in with [`OAuthProvider::Google`].
    Gmail,
}

impl ServerSettings {
    /// How the account signs in.
    pub const fn auth(&self) -> Auth {
        match self {
            Self::Imap(imap) => imap.auth,
            Self::Pop3(pop3) => pop3.auth,
            Self::Jmap(jmap) => jmap.auth,
            Self::Graph => Auth::OAuth2(OAuthProvider::Microsoft),
            Self::Gmail => Auth::OAuth2(OAuthProvider::Google),
        }
    }

    /// The login name, for protocols that have one.
    pub fn username(&self) -> Option<&str> {
        match self {
            Self::Imap(imap) => Some(&imap.username),
            Self::Pop3(pop3) => Some(&pop3.username),
            Self::Jmap(jmap) => Some(&jmap.username),
            Self::Graph | Self::Gmail => None,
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
            Self::Pop3(pop3) => plain(&pop3.incoming) || plain(&pop3.outgoing),
            Self::Jmap(_) | Self::Graph | Self::Gmail => false,
        }
    }

    /// The SMTP server mail is sent through; `None` when the protocol sends
    /// mail itself (JMAP, Graph, Gmail).
    pub const fn smtp(&self) -> Option<&Endpoint> {
        match self {
            Self::Imap(imap) => Some(&imap.outgoing),
            Self::Pop3(pop3) => Some(&pop3.outgoing),
            Self::Jmap(_) | Self::Graph | Self::Gmail => None,
        }
    }
}
