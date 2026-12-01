//! Providers that still accept a password (or app password) over IMAP, with
//! the servers they document. Microsoft is absent on purpose: Outlook.com
//! and Hotmail no longer allow basic authentication, so offering their
//! servers would only lead to a login that cannot work.

use fluxmail_proto::Security::{StartTls, Tls};
use fluxmail_proto::{Endpoint, Security, ServerSettings};

use crate::template::{Identity, expand};

const ADDRESS: &str = "%EMAILADDRESS%";
const LOCAL_PART: &str = "%EMAILLOCALPART%";

struct Server {
    host: &'static str,
    port: u16,
    security: Security,
}

impl Server {
    const fn new(host: &'static str, port: u16, security: Security) -> Self {
        Self {
            host,
            port,
            security,
        }
    }

    fn endpoint(&self) -> Endpoint {
        Endpoint {
            host: self.host.to_owned(),
            port: self.port,
            security: self.security,
        }
    }
}

struct Preset {
    /// Lower-case domains served by this provider.
    domains: &'static [&'static str],
    incoming: Server,
    outgoing: Server,
    /// Login name template, as in an autoconfig document.
    username: &'static str,
}

const PRESETS: &[Preset] = &[
    Preset {
        domains: &["gmail.com", "googlemail.com"],
        incoming: Server::new("imap.gmail.com", 993, Tls),
        outgoing: Server::new("smtp.gmail.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["icloud.com", "me.com", "mac.com"],
        incoming: Server::new("imap.mail.me.com", 993, Tls),
        outgoing: Server::new("smtp.mail.me.com", 587, StartTls),
        username: LOCAL_PART,
    },
    Preset {
        domains: &["yahoo.com"],
        incoming: Server::new("imap.mail.yahoo.com", 993, Tls),
        outgoing: Server::new("smtp.mail.yahoo.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["qq.com", "foxmail.com"],
        incoming: Server::new("imap.qq.com", 993, Tls),
        outgoing: Server::new("smtp.qq.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["163.com"],
        incoming: Server::new("imap.163.com", 993, Tls),
        outgoing: Server::new("smtp.163.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["126.com"],
        incoming: Server::new("imap.126.com", 993, Tls),
        outgoing: Server::new("smtp.126.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["yeah.net"],
        incoming: Server::new("imap.yeah.net", 993, Tls),
        outgoing: Server::new("smtp.yeah.net", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["sina.com"],
        incoming: Server::new("imap.sina.com", 993, Tls),
        outgoing: Server::new("smtp.sina.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["sina.cn"],
        incoming: Server::new("imap.sina.cn", 993, Tls),
        outgoing: Server::new("smtp.sina.cn", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["aliyun.com"],
        incoming: Server::new("imap.aliyun.com", 993, Tls),
        outgoing: Server::new("smtp.aliyun.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["fastmail.com"],
        incoming: Server::new("imap.fastmail.com", 993, Tls),
        outgoing: Server::new("smtp.fastmail.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["zoho.com"],
        incoming: Server::new("imap.zoho.com", 993, Tls),
        outgoing: Server::new("smtp.zoho.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["yandex.com", "yandex.ru"],
        incoming: Server::new("imap.yandex.com", 993, Tls),
        outgoing: Server::new("smtp.yandex.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["gmx.com"],
        incoming: Server::new("imap.gmx.com", 993, Tls),
        outgoing: Server::new("mail.gmx.com", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["gmx.net"],
        incoming: Server::new("imap.gmx.net", 993, Tls),
        outgoing: Server::new("mail.gmx.net", 465, Tls),
        username: ADDRESS,
    },
    Preset {
        domains: &["mail.ru"],
        incoming: Server::new("imap.mail.ru", 993, Tls),
        outgoing: Server::new("smtp.mail.ru", 465, Tls),
        username: ADDRESS,
    },
];

/// The built-in settings for `identity`'s domain, if it is a known provider's.
pub(crate) fn lookup(identity: &Identity<'_>) -> Option<ServerSettings> {
    let preset = PRESETS
        .iter()
        .find(|preset| preset.domains.contains(&identity.domain()))?;
    Some(ServerSettings {
        incoming: preset.incoming.endpoint(),
        outgoing: preset.outgoing.endpoint(),
        username: expand(preset.username, identity),
    })
}

#[cfg(test)]
pub(crate) fn domains() -> impl Iterator<Item = &'static str> {
    PRESETS
        .iter()
        .flat_map(|preset| preset.domains.iter().copied())
}
