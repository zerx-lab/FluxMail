//! Providers whose servers are documented, so no lookup is needed. Each
//! says how its accounts sign in: Gmail uses its API, Outlook.com, Yahoo,
//! AOL and Yandex use OAuth 2.0 over IMAP, Fastmail OAuth 2.0 over JMAP, and
//! iCloud and the rest take a password or an app password.
//! A custom domain whose MX points at a provider's hosting service gets
//! that provider's settings too.

use fluxmail_proto::Security::{StartTls, Tls};
use fluxmail_proto::{
    Auth, Endpoint, GmailSettings, ImapSettings, JmapSettings, OAuthProvider, Security,
    ServerSettings,
};

use crate::template::{Identity, expand};
use crate::valid;

const ADDRESS: &str = "%EMAILADDRESS%";
const LOCAL_PART: &str = "%EMAILLOCALPART%";

const MICROSOFT: Auth = Auth::OAuth2(OAuthProvider::Microsoft);
const YAHOO: Auth = Auth::OAuth2(OAuthProvider::Yahoo);
const AOL: Auth = Auth::OAuth2(OAuthProvider::Aol);
const YANDEX: Auth = Auth::OAuth2(OAuthProvider::Yandex);
const FASTMAIL: Auth = Auth::OAuth2(OAuthProvider::Fastmail);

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
    Gmail,
}

struct Preset {
    /// Lower-case domains served by this provider.
    domains: &'static [&'static str],
    /// Mail exchanger domains of this provider's hosting service: a custom
    /// domain whose best MX is at one of them reads its mail with these
    /// settings.
    mx: &'static [&'static str],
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
        // https://support.google.com/a/answer/16004259 (smtp.google.com, and
        // the legacy aspmx.l.google.com / googlemail.com hosts).
        mx: &["google.com", "googlemail.com"],
        access: Access::Gmail,
        username: ADDRESS,
        auth: Auth::OAuth2(OAuthProvider::Google),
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
        // https://learn.microsoft.com/en-us/exchange/mail-flow-best-practices/manage-mailboxes-using-microsoft-365-or-office-365
        // (`<domainKey>.mail.protection.outlook.com`).
        mx: &["outlook.com"],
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
        mx: &["yahoodns.net"],
        access: imap(
            Server::new("imap.mail.yahoo.com", 993, Tls),
            Server::new("smtp.mail.yahoo.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: YAHOO,
    },
    Preset {
        domains: &["aol.com", "aim.com"],
        mx: &[],
        access: imap(
            Server::new("imap.aol.com", 993, Tls),
            Server::new("smtp.aol.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: AOL,
    },
    Preset {
        domains: &["icloud.com", "me.com", "mac.com"],
        mx: &[],
        access: imap(
            Server::new("imap.mail.me.com", 993, Tls),
            Server::new("smtp.mail.me.com", 587, StartTls),
        ),
        username: LOCAL_PART,
        auth: Auth::Password,
    },
    Preset {
        domains: &["fastmail.com", "fastmail.fm"],
        // https://www.fastmail.help/hc/en-us/articles/1500000280261
        // (`in1-smtp` and `in2-smtp.messagingengine.com`).
        mx: &["messagingengine.com"],
        access: Access::Jmap {
            session_url: "https://api.fastmail.com/jmap/session",
        },
        username: ADDRESS,
        auth: FASTMAIL,
    },
    Preset {
        domains: &["qq.com", "foxmail.com"],
        mx: &[],
        access: imap(
            Server::new("imap.qq.com", 993, Tls),
            Server::new("smtp.qq.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["163.com"],
        mx: &[],
        access: imap(
            Server::new("imap.163.com", 993, Tls),
            Server::new("smtp.163.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["126.com"],
        mx: &[],
        access: imap(
            Server::new("imap.126.com", 993, Tls),
            Server::new("smtp.126.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["yeah.net"],
        mx: &[],
        access: imap(
            Server::new("imap.yeah.net", 993, Tls),
            Server::new("smtp.yeah.net", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["sina.com"],
        mx: &[],
        access: imap(
            Server::new("imap.sina.com", 993, Tls),
            Server::new("smtp.sina.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["sina.cn"],
        mx: &[],
        access: imap(
            Server::new("imap.sina.cn", 993, Tls),
            Server::new("smtp.sina.cn", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["aliyun.com"],
        mx: &[],
        access: imap(
            Server::new("imap.aliyun.com", 993, Tls),
            Server::new("smtp.aliyun.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["zoho.com"],
        mx: &[],
        access: imap(
            Server::new("imap.zoho.com", 993, Tls),
            Server::new("smtp.zoho.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["yandex.com", "yandex.ru"],
        // https://yandex.com/support/yandex-360/business/admin/en/domains/dns/mx
        // Yandex 360 for Business signs in with the same servers as Yandex Mail:
        // https://yandex.com/support/yandex-360/business/mail/en/mail-clients/others
        mx: &["mx.yandex.net"],
        access: imap(
            Server::new("imap.yandex.com", 993, Tls),
            Server::new("smtp.yandex.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: YANDEX,
    },
    Preset {
        domains: &["gmx.com"],
        mx: &[],
        access: imap(
            Server::new("imap.gmx.com", 993, Tls),
            Server::new("mail.gmx.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["gmx.net"],
        mx: &[],
        access: imap(
            Server::new("imap.gmx.net", 993, Tls),
            Server::new("mail.gmx.net", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["mail.ru"],
        // VK WorkSpace (Mail.ru for business):
        // https://workspace.vk.ru/docs/saas/get-started/setup/mx-record
        // names `emx.mail.ru`, and its client settings are the servers above:
        // https://workspace.vk.ru/docs/saas/user-guides/ru/mail/clients
        mx: &["emx.mail.ru"],
        access: imap(
            Server::new("imap.mail.ru", 993, Tls),
            Server::new("smtp.mail.ru", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    Preset {
        domains: &["mailbox.org"],
        mx: &[],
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
        mx: &[],
        access: Access::Imap {
            incoming: Server::new("posteo.de", 993, Tls),
            outgoing: Server::new("posteo.de", 465, Tls),
            // Posteo documents no ManageSieve access for clients.
            sieve: None,
        },
        username: ADDRESS,
        auth: Auth::Password,
    },
    // Hosted business mail: the servers differ from the provider's personal
    // service, and no personal address has a domain of its own.
    //
    // Zoho Mail, US data centre: https://www.zoho.com/mail/help/imap-access.html
    // (paid organisations use the `pro` hosts) and
    // https://www.zoho.com/mail/help/adminconsole/configure-email-delivery.html
    // (`mx.zoho.com`, `mx2.zoho.com`, `mx3.zoho.com`). The other data centres
    // are not listed: their SMTP hosts are not documented.
    Preset {
        domains: &[],
        mx: &["mx.zoho.com", "mx2.zoho.com", "mx3.zoho.com"],
        access: imap(
            Server::new("imappro.zoho.com", 993, Tls),
            Server::new("smtppro.zoho.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    // Tencent Exmail (WeCom mail):
    // https://open.work.weixin.qq.com/help2/pc/19773 (`mxbiz1.qq.com`,
    // `mxbiz2.qq.com`) and https://open.work.weixin.qq.com/help2/pc/19886
    // (`imap.exmail.qq.com`, `smtp.exmail.qq.com`).
    Preset {
        domains: &[],
        mx: &["mxbiz1.qq.com", "mxbiz2.qq.com"],
        access: imap(
            Server::new("imap.exmail.qq.com", 993, Tls),
            Server::new("smtp.exmail.qq.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    // Alibaba Mail: MX hosts from
    // https://www.alibabacloud.com/help/en/dns/pubz-add-mailbox-resolution
    // and https://help.aliyun.com/zh/document_detail/446249.html (the older
    // `mxhichina.com` pair); servers from
    // https://help.aliyun.com/zh/document_detail/467938.html.
    Preset {
        domains: &[],
        mx: &[
            "mx1.qiye.aliyun.com",
            "mx2.qiye.aliyun.com",
            "mx3.qiye.aliyun.com",
            "mxn.mxhichina.com",
            "mxw.mxhichina.com",
        ],
        access: imap(
            Server::new("imap.qiye.aliyun.com", 993, Tls),
            Server::new("smtp.qiye.aliyun.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    // NetEase Qiye mail (Hangzhou): MX hosts from
    // https://office.163.com/helpCenter/mail/d/1892497169465356290.html,
    // servers from https://office.163.com/helpCenter/mail/d/1892514568632098818.html.
    Preset {
        domains: &[],
        mx: &["hzmx01.mxmail.netease.com", "hzmx02.mxmail.netease.com"],
        access: imap(
            Server::new("imaphz.qiye.163.com", 993, Tls),
            Server::new("smtphz.qiye.163.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
    // NetEase Qiye mail (North China): MX and server hosts from the `bj`
    // region in https://qiye.163.com/public/js/intro.js, the script of
    // NetEase's own DNS setup page; ports from
    // https://qiye.163.com/help/client-profile-en.html.
    Preset {
        domains: &[],
        mx: &[
            "qiye163mx01.mxmail.netease.com",
            "qiye163mx02.mxmail.netease.com",
        ],
        access: imap(
            Server::new("imap.qiye.163.com", 993, Tls),
            Server::new("smtp.qiye.163.com", 465, Tls),
        ),
        username: ADDRESS,
        auth: Auth::Password,
    },
];

/// Documented CardDAV servers of providers with a known domain list. A
/// provider's contacts service is separate from its mail servers, so these
/// are published settings, not derived from the mail endpoints. iCloud is
/// left out: its CardDAV service redirects to a per-account host, which the
/// CardDAV connector refuses because credentials stay on one host.
const CARDDAV: &[(&[&str], &str)] = &[
    // Yahoo Help: "CardDAV server settings" (carddav.address.yahoo.com).
    (
        &[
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
        "https://carddav.address.yahoo.com",
    ),
    // AOL contacts are served by Yahoo's CardDAV endpoint.
    (&["aol.com", "aim.com"], "https://carddav.address.yahoo.com"),
    // https://www.fastmail.help/hc/en-us/articles/1500000279641
    (
        &["fastmail.com", "fastmail.fm"],
        "https://carddav.fastmail.com",
    ),
    // https://www.zoho.com/contacts/help/carddav.html
    (&["zoho.com"], "https://contacts.zoho.com"),
    // https://yandex.com/support/mail/mail-clients/others.html
    (&["yandex.com", "yandex.ru"], "https://carddav.yandex.ru"),
    // GMX Help: "CardDAV-Server". The international service (gmx.com) and the
    // German one (gmx.net) each have their own.
    (&["gmx.com"], "https://carddav.gmx.com"),
    (&["gmx.net"], "https://carddav.gmx.net"),
    // WEB.DE Help: "CardDAV-Server" (carddav.web.de).
    (&["web.de"], "https://carddav.web.de"),
    // https://kb.mailbox.org/en/private/carddav
    (&["mailbox.org"], "https://dav.mailbox.org"),
    // Posteo Help: "CardDAV" (posteo.de:8443).
    (
        &[
            "posteo.de",
            "posteo.net",
            "posteo.eu",
            "posteo.at",
            "posteo.ch",
        ],
        "https://posteo.de:8443",
    ),
];

/// The documented CardDAV server of the provider serving `domain`, when it
/// has one.
pub(crate) fn carddav(domain: &str) -> Option<&'static str> {
    CARDDAV
        .iter()
        .find(|(domains, _)| domains.iter().any(|base| valid::within(domain, base)))
        .map(|(_, url)| *url)
}

/// OAuth hosts: the provider that signs in to a server of this domain.
const OAUTH_HOSTS: &[(&str, OAuthProvider)] = &[
    ("gmail.com", OAuthProvider::Google),
    ("googlemail.com", OAuthProvider::Google),
    ("office365.com", OAuthProvider::Microsoft),
    ("outlook.com", OAuthProvider::Microsoft),
    ("yahoo.com", OAuthProvider::Yahoo),
    ("aol.com", OAuthProvider::Aol),
    ("yandex.com", OAuthProvider::Yandex),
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
    Some(settings(preset, identity))
}

/// The settings for a custom domain whose mail exchanger is `host`, when
/// `host` belongs to a hosting provider with built-in settings.
pub(crate) fn hosted(host: &str, identity: &Identity<'_>) -> Option<ServerSettings> {
    let preset = PRESETS
        .iter()
        .find(|preset| preset.mx.iter().any(|mx| valid::within(host, mx)))?;
    Some(settings(preset, identity))
}

fn settings(preset: &Preset, identity: &Identity<'_>) -> ServerSettings {
    match &preset.access {
        Access::Imap {
            incoming,
            outgoing,
            sieve,
        } => ServerSettings::Imap(ImapSettings {
            incoming: incoming.endpoint(),
            outgoing: outgoing.endpoint(),
            username: expand(preset.username, identity),
            auth: preset.auth.clone(),
            sieve: sieve.as_ref().map(Server::endpoint),
        }),
        Access::Jmap { session_url } => ServerSettings::Jmap(JmapSettings {
            session_url: (*session_url).to_owned(),
            username: expand(preset.username, identity),
            auth: preset.auth.clone(),
            account_id: None,
        }),
        Access::Gmail => ServerSettings::Gmail(GmailSettings::default()),
    }
}

/// The OAuth 2.0 provider that signs in to the mail server `host`.
pub(crate) fn oauth_provider(host: &str) -> Option<OAuthProvider> {
    OAUTH_HOSTS
        .iter()
        .find(|(domain, _)| valid::within(host, domain))
        .map(|(_, provider)| provider.clone())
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

    fn settings_for(address: &str) -> Option<ServerSettings> {
        let address = EmailAddress::parse(address).unwrap();
        lookup(&Identity::new(&address).unwrap())
    }

    #[test]
    fn every_preset_is_well_formed() {
        let address = EmailAddress::parse("someone@example.org").unwrap();
        let identity = Identity::new(&address).unwrap();
        let mut listed_domains = Vec::new();
        let mut listed_mx = Vec::new();
        for preset in PRESETS {
            let label = preset
                .domains
                .first()
                .or(preset.mx.first())
                .copied()
                .unwrap();
            for name in preset.domains.iter().chain(preset.mx).copied() {
                assert_eq!(name, name.to_ascii_lowercase());
                assert!(valid::is_host(name), "{name}");
            }
            for domain in preset.domains {
                assert!(!listed_domains.contains(domain), "{domain} is listed twice");
                listed_domains.push(domain);
            }
            for host in preset.mx {
                assert!(!listed_mx.contains(host), "{host} is listed twice");
                listed_mx.push(host);
            }
            match settings(preset, &identity) {
                ServerSettings::Imap(imap) => {
                    for endpoint in [
                        Some(&imap.incoming),
                        Some(&imap.outgoing),
                        imap.sieve.as_ref(),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        assert!(valid::is_host(&endpoint.host), "{label}");
                        assert!(valid::is_port(endpoint.port), "{label}");
                    }
                    assert_eq!(imap.incoming.port, 993, "{label}");
                    assert_eq!(imap.incoming.security, Tls, "{label}");
                    if let Some(sieve) = imap.sieve {
                        assert_eq!((sieve.port, sieve.security), (4190, StartTls), "{label}");
                    }
                    assert!(!imap.username.is_empty(), "{label}");
                    assert!(
                        !matches!(imap.auth, Auth::Token),
                        "{label}: a token is for JMAP"
                    );
                }
                ServerSettings::Jmap(jmap) => {
                    assert!(valid::https_host(&jmap.session_url).is_some(), "{label}");
                    assert_eq!(jmap.auth, FASTMAIL, "{label}");
                }
                ServerSettings::Gmail(_) => {}
                other => panic!("{label}: {other:?}"),
            }
        }
        assert!(domains().count() >= 40);
    }

    #[test]
    fn oauth_providers_match_their_servers() {
        for domain in domains() {
            let Some(ServerSettings::Imap(imap)) = settings_for(&format!("someone@{domain}"))
            else {
                continue;
            };
            let hosted_by = oauth_provider(&imap.incoming.host);
            match imap.auth {
                Auth::OAuth2(provider) => {
                    assert_eq!(hosted_by.as_ref(), Some(&provider), "{domain}");
                    assert_eq!(
                        oauth_provider(&imap.outgoing.host).as_ref(),
                        Some(&provider),
                        "{domain}"
                    );
                }
                _ => assert_eq!(hosted_by, None, "{domain}"),
            }
        }
        assert_eq!(oauth_provider("evilgmail.com"), None);
        assert_eq!(oauth_provider("gmail.com.evil.net"), None);
    }

    /// The IMAP settings a custom domain gets when its mail exchanger is `host`.
    fn hosted_imap(host: &str) -> ImapSettings {
        let address = EmailAddress::parse("ann@example.org").unwrap();
        match hosted(host, &Identity::new(&address).unwrap()) {
            Some(ServerSettings::Imap(imap)) => imap,
            other => panic!("{host}: {other:?}"),
        }
    }

    /// Every host in `mx` leads to password sign-in on these TLS servers,
    /// with the full address as the login; a look-alike host leads nowhere.
    fn assert_hosted_password(mx: &[&str], incoming: &str, outgoing: &str) {
        assert_hosted(mx, incoming, outgoing, Auth::Password);
    }

    /// Every host in `mx` leads to `auth` on these TLS servers.
    fn assert_hosted(mx: &[&str], incoming: &str, outgoing: &str, auth: Auth) {
        for host in mx {
            let imap = hosted_imap(host);
            assert_eq!(imap.incoming.host, incoming, "{host}");
            assert_eq!((imap.incoming.port, imap.incoming.security), (993, Tls));
            assert_eq!(imap.outgoing.host, outgoing, "{host}");
            assert_eq!((imap.outgoing.port, imap.outgoing.security), (465, Tls));
            assert_eq!(imap.username, "ann@example.org", "{host}");
            assert_eq!(imap.auth, auth, "{host}");
            assert_eq!(imap.sieve, None, "{host}");
            let address = EmailAddress::parse("ann@example.org").unwrap();
            let identity = Identity::new(&address).unwrap();
            assert!(hosted(&format!("not{host}"), &identity).is_none());
            assert!(hosted(&format!("{host}.evil.net"), &identity).is_none());
        }
    }

    #[test]
    fn google_workspace_mx_maps_to_gmail() {
        let address = EmailAddress::parse("ann@example.org").unwrap();
        let identity = Identity::new(&address).unwrap();
        for host in [
            "aspmx.l.google.com",
            "alt1.aspmx.l.google.com",
            "smtp.google.com",
            "aspmx2.googlemail.com",
        ] {
            assert_eq!(
                hosted(host, &identity),
                Some(ServerSettings::Gmail(GmailSettings::default()))
            );
        }
        assert!(hosted("mx.notgoogle.com", &identity).is_none());
        assert!(hosted("mx.example.org", &identity).is_none());
    }

    #[test]
    fn microsoft_365_mx_maps_to_microsoft() {
        let imap = hosted_imap("example-org.mail.protection.outlook.com");
        assert_eq!(imap.incoming.host, "outlook.office365.com");
        assert_eq!(imap.auth, MICROSOFT);
    }

    #[test]
    fn fastmail_mx_maps_to_jmap() {
        let address = EmailAddress::parse("ann@example.org").unwrap();
        let identity = Identity::new(&address).unwrap();
        for host in [
            "in1-smtp.messagingengine.com",
            "in2-smtp.messagingengine.com",
        ] {
            let Some(ServerSettings::Jmap(jmap)) = hosted(host, &identity) else {
                panic!("{host}");
            };
            assert_eq!(jmap.session_url, "https://api.fastmail.com/jmap/session");
            assert_eq!(jmap.auth, FASTMAIL);
        }
    }

    #[test]
    fn zoho_us_mx_maps_to_the_paid_organisation_servers() {
        assert_hosted_password(
            &["mx.zoho.com", "mx2.zoho.com", "mx3.zoho.com"],
            "imappro.zoho.com",
            "smtppro.zoho.com",
        );
        // Other data centres have other servers, which are not built in.
        let address = EmailAddress::parse("ann@example.org").unwrap();
        let identity = Identity::new(&address).unwrap();
        assert!(hosted("mx.zoho.eu", &identity).is_none());
    }

    #[test]
    fn yandex_360_mx_maps_to_yandex_mail() {
        assert_hosted(
            &["mx.yandex.net"],
            "imap.yandex.com",
            "smtp.yandex.com",
            Auth::OAuth2(OAuthProvider::Yandex),
        );
    }

    #[test]
    fn vk_workspace_mx_maps_to_mail_ru() {
        assert_hosted_password(&["emx.mail.ru"], "imap.mail.ru", "smtp.mail.ru");
    }

    #[test]
    fn tencent_exmail_mx_maps_to_exmail_servers() {
        assert_hosted_password(
            &["mxbiz1.qq.com", "mxbiz2.qq.com"],
            "imap.exmail.qq.com",
            "smtp.exmail.qq.com",
        );
    }

    #[test]
    fn alibaba_mail_mx_maps_to_qiye_servers() {
        assert_hosted_password(
            &[
                "mx1.qiye.aliyun.com",
                "mx2.qiye.aliyun.com",
                "mx3.qiye.aliyun.com",
                "mxn.mxhichina.com",
                "mxw.mxhichina.com",
            ],
            "imap.qiye.aliyun.com",
            "smtp.qiye.aliyun.com",
        );
    }

    #[test]
    fn netease_qiye_mx_maps_to_hangzhou_servers() {
        assert_hosted_password(
            &["hzmx01.mxmail.netease.com", "hzmx02.mxmail.netease.com"],
            "imaphz.qiye.163.com",
            "smtphz.qiye.163.com",
        );
    }

    #[test]
    fn netease_qiye_north_china_mx_maps_to_its_own_servers() {
        assert_hosted_password(
            &[
                "qiye163mx01.mxmail.netease.com",
                "qiye163mx02.mxmail.netease.com",
            ],
            "imap.qiye.163.com",
            "smtp.qiye.163.com",
        );
    }

    #[test]
    fn mailbox_org_documents_a_managesieve_server() {
        let Some(ServerSettings::Imap(imap)) = settings_for("ann@mailbox.org") else {
            panic!("mailbox.org");
        };
        let sieve = imap.sieve.unwrap();
        assert_eq!(
            (sieve.host.as_str(), sieve.port, sieve.security),
            ("imap.mailbox.org", 4190, StartTls)
        );
    }
}
