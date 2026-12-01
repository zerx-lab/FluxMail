//! Providers whose servers are documented, so no lookup is needed. Each
//! says how its accounts sign in: Gmail, Outlook.com, Yahoo and AOL refuse
//! a password over IMAP and take OAuth 2.0 only; iCloud and the rest take a
//! password or an app password; Fastmail is reached over JMAP with an API
//! token.

use fluxmail_proto::Security::{StartTls, Tls};
use fluxmail_proto::{
    Auth, Endpoint, ImapSettings, JmapSettings, OAuthProvider, Security, ServerSettings,
};

use crate::template::{Identity, expand};
use crate::valid;

const ADDRESS: &str = "%EMAILADDRESS%";
const LOCAL_PART: &str = "%EMAILLOCALPART%";

const GOOGLE: Auth = Auth::OAuth2(OAuthProvider::Google);
const MICROSOFT: Auth = Auth::OAuth2(OAuthProvider::Microsoft);
const YAHOO: Auth = Auth::OAuth2(OAuthProvider::Yahoo);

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

/// How a provider's mail is reached.
enum Access {
    Imap {
        incoming: Server,
        outgoing: Server,
        /// The ManageSieve server, where the provider documents one.
        sieve: Option<Server>,
    },
    Jmap {
        session_url: &'static str,
    },
}

struct Preset {
    /// Lower-case domains served by this provider.
    domains: &'static [&'static str],
    access: Access,
    /// Login name template, as in an autoconfig document.
    username: &'static str,
    auth: Auth,
}

const fn imap(incoming: Server, outgoing: Server) -> Access {
    Access::Imap {
        incoming,
        outgoing,
        sieve: None,
    }
}

const PRESETS: &[Preset] = &[
    Preset {
        domains: &["gmail.com", "googlemail.com"],
        access: imap(
            Server::new("imap.gmail.com", 993, Tls),
            Server::new("smtp.gmail.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: GOOGLE,
    },
    Preset {
        domains: &[
            "outlook.com",
            "hotmail.com",
            "live.com",
            "msn.com",
            "windowslive.com",
            "outlook.fr",
            "outlook.de",
            "outlook.es",
            "outlook.it",
            "outlook.jp",
            "hotmail.co.uk",
            "hotmail.fr",
            "hotmail.de",
            "hotmail.it",
            "hotmail.es",
            "live.co.uk",
            "live.fr",
            "live.de",
            "live.it",
            "live.nl",
            "live.ca",
            "live.com.au",
        ],
        access: imap(
            Server::new("outlook.office365.com", 993, Tls),
            Server::new("smtp-mail.outlook.com", 587, StartTls),
        ),
        username: ADDRESS,
        auth: MICROSOFT,
    },
    Preset {
        domains: &[
            "yahoo.com",
            "ymail.com",
            "rocketmail.com",
            "yahoo.co.uk",
            "yahoo.fr",
            "yahoo.de",
            "yahoo.it",
            "yahoo.es",
            "yahoo.ca",
            "yahoo.com.au",
            "yahoo.co.in",
            "yahoo.in",
            "yahoo.com.br",
            "yahoo.com.mx",
            "yahoo.com.ar",
        ],
        access: imap(
            Server::new("imap.mail.yahoo.com", 993, Tls),
            Server::new("smtp.mail.yahoo.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: YAHOO,
    },
    Preset {
        domains: &["aol.com", "aim.com"],
        access: imap(
            Server::new("imap.aol.com", 993, Tls),
            Server::new("smtp.aol.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: YAHOO,
    },
    Preset {
        domains: &["icloud.com", "me.com", "mac.com"],
        access: imap(
            Server::new("imap.mail.me.com", 993, Tls),
            Server::new("smtp.mail.me.com", 587, StartTls),
        ),
        username: LOCAL_PART,
        auth: Auth::Password,
    },
    Preset {
        domains: &["fastmail.com", "fastmail.fm"],
        access: Access::Jmap {
            session_url: "https://api.fastmail.com/jmap/session",
        },
        username: ADDRESS,
        auth: Auth::Token,
    },
    Preset {
        domains: &["qq.com", "foxmail.com"],
        access: imap(
            Server::new("imap.qq.com", 993, Tls),
            Server::new("smtp.qq.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["163.com"],
        access: imap(
            Server::new("imap.163.com", 993, Tls),
            Server::new("smtp.163.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["126.com"],
        access: imap(
            Server::new("imap.126.com", 993, Tls),
            Server::new("smtp.126.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["yeah.net"],
        access: imap(
            Server::new("imap.yeah.net", 993, Tls),
            Server::new("smtp.yeah.net", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["sina.com"],
        access: imap(
            Server::new("imap.sina.com", 993, Tls),
            Server::new("smtp.sina.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["sina.cn"],
        access: imap(
            Server::new("imap.sina.cn", 993, Tls),
            Server::new("smtp.sina.cn", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["aliyun.com"],
        access: imap(
            Server::new("imap.aliyun.com", 993, Tls),
            Server::new("smtp.aliyun.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["zoho.com"],
        access: imap(
            Server::new("imap.zoho.com", 993, Tls),
            Server::new("smtp.zoho.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["yandex.com", "yandex.ru"],
        access: imap(
            Server::new("imap.yandex.com", 993, Tls),
            Server::new("smtp.yandex.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["gmx.com"],
        access: imap(
            Server::new("imap.gmx.com", 993, Tls),
            Server::new("mail.gmx.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["gmx.net"],
        access: imap(
            Server::new("imap.gmx.net", 993, Tls),
            Server::new("mail.gmx.net", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["mail.ru"],
        access: imap(
            Server::new("imap.mail.ru", 993, Tls),
            Server::new("smtp.mail.ru", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["mailbox.org"],
        access: Access::Imap {
            incoming: Server::new("imap.mailbox.org", 993, Tls),
            outgoing: Server::new("smtp.mailbox.org", 465, Tls),
            sieve: Some(Server::new("imap.mailbox.org", 4190, StartTls)),
        },
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &[
            "posteo.de",
            "posteo.net",
            "posteo.eu",
            "posteo.at",
            "posteo.ch",
        ],
        access: Access::Imap {
            incoming: Server::new("posteo.de", 993, Tls),
            outgoing: Server::new("posteo.de", 465, Tls),
            // Posteo documents no ManageSieve access for clients.
            sieve: None,
        },
        username: ADDRESS,
        auth: Auth::Password,
    },
];

/// Mail hosts of hosting providers, and the preset domain whose settings
/// serve every customer of the host: a custom domain whose MX points here
/// reads its mail where the provider's own addresses do.
const HOSTED: &[(&str, &str)] = &[
    ("google.com", "gmail.com"),
    ("googlemail.com", "gmail.com"),
    ("outlook.com", "outlook.com"),
    ("yahoodns.net", "yahoo.com"),
    ("messagingengine.com", "fastmail.com"),
];

/// OAuth hosts: the provider that signs in to a server of this domain.
const OAUTH_HOSTS: &[(&str, OAuthProvider)] = &[
    ("gmail.com", OAuthProvider::Google),
    ("googlemail.com", OAuthProvider::Google),
    ("office365.com", OAuthProvider::Microsoft),
    ("outlook.com", OAuthProvider::Microsoft),
    ("yahoo.com", OAuthProvider::Yahoo),
    ("aol.com", OAuthProvider::Yahoo),
];

/// The built-in settings for `identity`'s domain, if it is a known provider's.
pub(crate) fn lookup(identity: &Identity<'_>) -> Option<ServerSettings> {
    lookup_domain(identity.domain(), identity)
}

/// The settings of the provider serving `domain`, with `identity`'s login.
pub(crate) fn lookup_domain(domain: &str, identity: &Identity<'_>) -> Option<ServerSettings> {
    let preset = PRESETS
        .iter()
        .find(|preset| preset.domains.contains(&domain))?;
    let username = expand(preset.username, identity);
    Some(match &preset.access {
        Access::Imap {
            incoming,
            outgoing,
            sieve,
        } => ServerSettings::Imap(ImapSettings {
            incoming: incoming.endpoint(),
            outgoing: outgoing.endpoint(),
            username,
            auth: preset.auth,
            sieve: sieve.as_ref().map(Server::endpoint),
        }),
        Access::Jmap { session_url } => ServerSettings::Jmap(JmapSettings {
            session_url: (*session_url).to_owned(),
            username,
            auth: preset.auth,
        }),
    })
}

/// The settings for a custom domain whose mail exchanger is `host`, when
/// `host` belongs to a hosting provider with built-in settings.
pub(crate) fn hosted(host: &str, identity: &Identity<'_>) -> Option<ServerSettings> {
    let (_, preset) = HOSTED
        .iter()
        .find(|(domain, _)| valid::within(host, domain))?;
    lookup_domain(preset, identity)
}

/// The OAuth 2.0 provider that signs in to the mail server `host`.
pub(crate) fn oauth_provider(host: &str) -> Option<OAuthProvider> {
    OAUTH_HOSTS
        .iter()
        .find(|(domain, _)| valid::within(host, domain))
        .map(|(_, provider)| *provider)
}

#[cfg(test)]
pub(crate) fn domains() -> impl Iterator<Item = &'static str> {
    PRESETS
        .iter()
        .flat_map(|preset| preset.domains.iter().copied())
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::EmailAddress;

    use super::*;

    fn settings(address: &str) -> Option<ServerSettings> {
        let address = EmailAddress::parse(address).unwrap();
        lookup(&Identity::new(&address).unwrap())
    }

    #[test]
    fn every_preset_is_well_formed() {
        let mut seen = Vec::new();
        for domain in domains() {
            assert!(!seen.contains(&domain), "{domain} is listed twice");
            seen.push(domain);
            assert_eq!(domain, domain.to_ascii_lowercase());
            let found = settings(&format!("someone@{domain}")).unwrap();
            match found {
                ServerSettings::Imap(imap) => {
                    for endpoint in [
                        Some(&imap.incoming),
                        Some(&imap.outgoing),
                        imap.sieve.as_ref(),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        assert!(valid::is_host(&endpoint.host), "{domain}");
                        assert!(valid::is_port(endpoint.port), "{domain}");
                    }
                    assert_eq!(imap.incoming.port, 993, "{domain}");
                    assert_eq!(imap.incoming.security, Tls, "{domain}");
                    if let Some(sieve) = imap.sieve {
                        assert_eq!((sieve.port, sieve.security), (4190, StartTls), "{domain}");
                    }
                    assert!(!imap.username.is_empty(), "{domain}");
                    assert!(
                        !matches!(imap.auth, Auth::Token),
                        "{domain}: a token is for JMAP"
                    );
                }
                ServerSettings::Jmap(jmap) => {
                    assert!(valid::https_host(&jmap.session_url).is_some(), "{domain}");
                    assert_eq!(jmap.auth, Auth::Token, "{domain}");
                }
                other => panic!("{domain}: {other:?}"),
            }
        }
        assert!(seen.len() >= 40);
    }

    #[test]
    fn oauth_providers_match_their_servers() {
        for domain in domains() {
            let Some(ServerSettings::Imap(imap)) = settings(&format!("someone@{domain}")) else {
                continue;
            };
            let hosted_by = oauth_provider(&imap.incoming.host);
            match imap.auth {
                Auth::OAuth2(provider) => {
                    assert_eq!(hosted_by, Some(provider), "{domain}");
                    assert_eq!(
                        oauth_provider(&imap.outgoing.host),
                        Some(provider),
                        "{domain}"
                    );
                }
                _ => assert_eq!(hosted_by, None, "{domain}"),
            }
        }
        assert_eq!(oauth_provider("evilgmail.com"), None);
        assert_eq!(oauth_provider("gmail.com.evil.net"), None);
    }

    #[test]
    fn hosted_domains_map_to_presets() {
        let address = EmailAddress::parse("ann@example.org").unwrap();
        let identity = Identity::new(&address).unwrap();
        let Some(ServerSettings::Imap(google)) = hosted("alt1.aspmx.l.google.com", &identity)
        else {
            panic!("google");
        };
        assert_eq!(google.incoming.host, "imap.gmail.com");
        assert_eq!(google.username, "ann@example.org");
        assert_eq!(google.auth, GOOGLE);
        let Some(ServerSettings::Imap(microsoft)) =
            hosted("example-org.mail.protection.outlook.com", &identity)
        else {
            panic!("microsoft");
        };
        assert_eq!(microsoft.incoming.host, "outlook.office365.com");
        assert_eq!(microsoft.auth, MICROSOFT);
        assert!(matches!(
            hosted("in1-smtp.messagingengine.com", &identity),
            Some(ServerSettings::Jmap(_))
        ));
        assert!(hosted("mx.notgoogle.com", &identity).is_none());
        assert!(hosted("mx.example.org", &identity).is_none());
        for (_, preset) in HOSTED {
            assert!(
                lookup_domain(preset, &identity).is_some(),
                "{preset} is not a preset"
            );
        }
    }
}
